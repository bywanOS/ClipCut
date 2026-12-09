// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! Which release this is, which releases are out, and putting one of them
//! in this one's place.
//!
//! A release may carry a `manifest.json` naming each platform's package
//! with its URL, its size and its SHA-256 - the release workflow writes
//! it. That is the first road a switch reads: the list of releases comes
//! from GitHub's API, the package for this machine from the chosen
//! release's manifest, and the bytes are checked against the manifest's
//! digest before they are put anywhere, the road the models take (see
//! [`crate::models`]).
//!
//! ClipCut's own releases (bywanOS/ClipCut) do not carry that manifest
//! yet, so there is a second road: the release's own assets, as GitHub's
//! API lists them. The best asset for this machine is downloaded,
//! checked against the SHA-256 digest GitHub reports for it when it
//! reports one, and then either run (an installer) or left in the
//! updates folder for the person to open (a zip, a portable build).
//! Which road was taken - and whether a digest was checked - is part of
//! the result ([`PackageSource`]), so the page can say exactly what
//! happened and never claim a check that did not run.
//!
//! Only offerable releases are offered (see [`Version::offerable`]).
//! Versioning restarted at 0.011 - the first build that can update
//! itself from inside the app - so the legacy Concat-era 0.2.x releases
//! (up to 0.2.13) are never offered, even though their numbers sort
//! above 0.011.
//!
//! How a package goes in place is the platform's affair. Windows runs the
//! installer, which replaces the files once the app has closed. macOS
//! copies the app out of the disk image over the bundle this is running
//! from. An AppImage is written over the file it was started from. A .deb,
//! an .rpm or a pacman package is handed to the desktop's installer. The
//! caller closes the app where that is needed and [`relaunch`] starts the
//! new one.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;

use clipcut_core::Halt;

use crate::dirs::AppDirs;
use crate::models;

/// The repository the releases are read from.
pub const REPO: &str = "bywanOS/ClipCut";

/// The first release of the restarted versioning: 0.011 - one dot,
/// as Bywan writes it (11 is his special number, chosen 2026-12-07);
/// internally 0.11.0, the first build with in-app update. The
/// earliest release ever offered.
pub const FIRST_OFFERABLE: Version = Version::new(0, 11, 0);

/// The last legacy Concat-era release. Everything 0.2.x up to this is
/// from before the restart and is never offered as an update, however
/// its number compares to the running build.
pub const LAST_LEGACY: Version = Version::new(0, 2, 13);

/// GitHub's list of the repository's releases, newest first. A hundred
/// covers years of releases at this pace.
const RELEASES_URL: &str = "https://api.github.com/repos/bywanOS/ClipCut/releases?per_page=100";

/// A release's number: `0.2.5`. A tag carries a `v` in front of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    /// The first number.
    pub major: u64,
    /// The second.
    pub minor: u64,
    /// The third.
    pub patch: u64,
}

impl Version {
    /// The version with these three numbers.
    pub const fn new(major: u64, minor: u64, patch: u64) -> Version {
        Version {
            major,
            minor,
            patch,
        }
    }

    /// `0.011`, `v0.011` (one dot, the restarted scheme: minor 11,
    /// patch 0), or the three-part `0.2.5` / `v0.2.5`. Anything else -
    /// a pre-release such as `v0.3.0-beta.1`, the `nightly` tag, one
    /// number - is `None`: not a release a person is offered.
    pub fn parse(text: &str) -> Option<Version> {
        let text = text.trim();
        let text = text.strip_prefix('v').unwrap_or(text);
        let mut parts = text.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = match parts.next() {
            Some(part) => part.parse().ok()?,
            None => 0,
        };
        if parts.next().is_some() {
            return None;
        }
        Some(Version::new(major, minor, patch))
    }

    /// The version this binary was built as: the workspace's.
    pub fn current() -> Version {
        Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or(Version::new(0, 0, 0))
    }

    /// The release's tag: `v0.011`.
    pub fn tag(self) -> String {
        format!("v{self}")
    }

    /// Whether a release with this version may be offered as an update.
    /// New-scheme releases from [`FIRST_OFFERABLE`] on are; legacy
    /// Concat-era releases (0.2.x up to [`LAST_LEGACY`]) never are -
    /// offering one would send a person backwards to a build with no
    /// in-app update.
    pub fn offerable(self) -> bool {
        let legacy = self.major == 0 && self.minor == 2 && self.patch <= LAST_LEGACY.patch;
        self >= FIRST_OFFERABLE && !legacy
    }
}

impl fmt::Display for Version {
    /// One dot when the patch is zero - `0.011`, as Bywan writes the
    /// restarted scheme - and three parts otherwise (`0.2.13`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.patch == 0 {
            write!(f, "{}.{:03}", self.major, self.minor)
        } else {
            write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
        }
    }
}

/// One file attached to a release, as GitHub's API lists it: the second
/// road to a package when the release carries no manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    /// Its file name, `ClipCut-0.011-windows-x86_64-setup.exe`.
    pub name: String,
    /// Where to fetch it (the asset's `browser_download_url`).
    pub url: String,
    /// Its size in bytes; zero when GitHub did not say.
    pub bytes: u64,
    /// Its SHA-256 as lowercase hex, from the asset's `digest`
    /// (`sha256:...`); `None` when GitHub reports none, in which case
    /// the download cannot be digest-checked and the page must say so.
    pub sha256: Option<String>,
}

/// One release a person can switch to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// Its number.
    pub version: Version,
    /// Its tag on GitHub, `v0.2.5`, which names its download folder.
    pub tag: String,
    /// The day it was published, `2026-09-24`; empty when GitHub did not
    /// say.
    pub published: String,
    /// The files attached to it, in GitHub's order.
    pub assets: Vec<Asset>,
}

/// Reads GitHub's answer to the releases request: the stable, offerable
/// releases (see [`Version::offerable`]), newest first. Drafts and
/// pre-releases are left out, as is anything whose tag is not a plain
/// version.
pub fn releases_from_json(json: &str) -> Result<Vec<Release>, String> {
    let value: serde_json::Value = serde_json::from_str(json)
        .map_err(|error| format!("the release list does not read as JSON: {error}"))?;
    let Some(entries) = value.as_array() else {
        // GitHub answers an object with a message when it refuses: the
        // rate limit, for the most part.
        return Err(format!("GitHub answered: {}", github_message(&value)));
    };
    let mut releases: Vec<Release> = entries
        .iter()
        .filter_map(|entry| {
            let flag = |name: &str| {
                entry
                    .get(name)
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false)
            };
            if flag("draft") || flag("prerelease") {
                return None;
            }
            let tag = entry.get("tag_name")?.as_str()?;
            let version = Version::parse(tag)?;
            if !version.offerable() {
                return None;
            }
            let published = entry
                .get("published_at")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .chars()
                .take(10)
                .collect();
            let assets = entry
                .get("assets")
                .and_then(serde_json::Value::as_array)
                .map(|assets| {
                    assets
                        .iter()
                        .filter_map(|asset| {
                            let name = asset.get("name")?.as_str()?;
                            // The name goes into a path under the app's
                            // own folder, and comes off the network: a
                            // name with a folder in it is refused, not
                            // honoured - the manifest road's rule.
                            if name.is_empty()
                                || name.starts_with('.')
                                || name.contains(['/', '\\'])
                            {
                                return None;
                            }
                            Some(Asset {
                                name: name.to_owned(),
                                url: asset.get("browser_download_url")?.as_str()?.to_owned(),
                                bytes: asset
                                    .get("size")
                                    .and_then(serde_json::Value::as_u64)
                                    .unwrap_or(0),
                                sha256: asset
                                    .get("digest")
                                    .and_then(serde_json::Value::as_str)
                                    .and_then(|digest| digest.strip_prefix("sha256:"))
                                    .map(|digest| digest.trim().to_lowercase())
                                    .filter(|digest| {
                                        digest.len() == 64
                                            && digest.bytes().all(|b| b.is_ascii_hexdigit())
                                    }),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(Release {
                version,
                tag: tag.to_owned(),
                published,
                assets,
            })
        })
        .collect();
    releases.sort_by_key(|r| std::cmp::Reverse(r.version));
    releases.dedup_by(|a, b| a.version == b.version);
    Ok(releases)
}

/// The `message` of a GitHub error body, or the body's first line.
fn github_message(value: &serde_json::Value) -> String {
    value
        .get("message")
        .and_then(serde_json::Value::as_str)
        .map_or_else(
            || value.to_string().chars().take(200).collect(),
            str::to_owned,
        )
}

/// Asks GitHub for the releases; see [`releases_from_json`].
pub fn fetch_releases() -> Result<Vec<Release>, String> {
    releases_from_json(&get_text(RELEASES_URL)?)
}

/// Where this build sits among the releases.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    /// This build is the newest release.
    Latest,
    /// A newer release is out: this one.
    Behind(Version),
    /// This build is newer than any release: a build from the tree.
    Ahead,
    /// No offerable release is out.
    NoReleases,
}

/// Where `current` sits among `releases`.
pub fn standing(current: Version, releases: &[Release]) -> Standing {
    match releases.iter().map(|release| release.version).max() {
        None => Standing::NoReleases,
        Some(newest) if newest > current => Standing::Behind(newest),
        Some(newest) if newest < current => Standing::Ahead,
        Some(_) => Standing::Latest,
    }
}

/// The kind of package this build was installed from, which is the kind
/// that goes in its place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageKind {
    /// A macOS disk image with the app in it.
    Dmg,
    /// The Windows installer, `ClipCut-<version>-windows-<arch>-setup.exe`.
    Setup,
    /// The Windows Installer package, `ClipCut-<version>-windows-<arch>.msi`:
    /// the per-machine install an administrator deploys.
    Msi,
    /// A Linux AppImage: one file, started where it lies.
    AppImage,
    /// A Debian package.
    Deb,
    /// An RPM.
    Rpm,
    /// An Arch package.
    Pacman,
    /// An archive or a portable build from the release's assets - a
    /// `.zip`, a `.tar.gz`, a bare `.exe` that is the app itself. There
    /// is nothing to run that would replace this build, so it is left
    /// in the updates folder for the person to open.
    Archive,
}

impl PackageKind {
    /// The key the release manifest files the package under.
    pub fn key(self) -> &'static str {
        match self {
            PackageKind::Dmg => "dmg",
            PackageKind::Setup => "setup",
            PackageKind::Msi => "msi",
            PackageKind::AppImage => "appimage",
            PackageKind::Deb => "deb",
            PackageKind::Rpm => "rpm",
            PackageKind::Pacman => "pacman",
            PackageKind::Archive => "archive",
        }
    }
}

/// Why this build cannot be replaced from here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fixed {
    /// A Flatpak: Flatpak keeps it up to date.
    Flatpak,
    /// A phone: its app store keeps it up to date.
    Store,
    /// Not installed from any package this knows - a build from the tree,
    /// a distribution's own package.
    NotFromPackage,
}

/// How this build was installed, or why it cannot be switched from here.
/// Worked out once: on Linux it reads the package databases.
pub fn installed_as() -> Result<PackageKind, Fixed> {
    static KNOWN: OnceLock<Result<PackageKind, Fixed>> = OnceLock::new();
    *KNOWN.get_or_init(|| {
        if cfg!(target_os = "macos") {
            Ok(PackageKind::Dmg)
        } else if cfg!(target_os = "windows") {
            let dir = std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(Path::to_path_buf));
            windows_kind(
                dir.as_deref()
                    .is_some_and(|dir| dir.join("unins000.exe").is_file()),
                dir.as_deref().is_some_and(in_program_files),
            )
        } else if cfg!(target_os = "linux") {
            linux_kind(
                std::env::var_os("APPIMAGE").is_some(),
                std::env::var_os("FLATPAK_ID").is_some(),
                Path::new("/var/lib/dpkg/info/concat.list").exists(),
                pacman_has_concat(),
                rpm_has_concat(),
            )
        } else {
            Err(Fixed::Store)
        }
    })
}

/// A Windows install, from where the executable is and what sits beside
/// it. The setup leaves its
/// uninstaller beside the program; the .msi leaves none and always
/// installs under Program Files. Anything else - the portable zip, a build
/// from the tree - came from no installer, and an update from here would
/// put a second copy beside it rather than replace it.
fn windows_kind(uninstaller: bool, program_files: bool) -> Result<PackageKind, Fixed> {
    if uninstaller {
        Ok(PackageKind::Setup)
    } else if program_files {
        Ok(PackageKind::Msi)
    } else {
        Err(Fixed::NotFromPackage)
    }
}

/// Whether `dir` is under one of Windows' Program Files folders.
fn in_program_files(dir: &Path) -> bool {
    ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(std::env::var_os)
        .any(|root| dir.starts_with(root))
}

/// A Linux install, from what is on the machine: an AppImage says so in
/// the environment, and a package is in its manager's database.
fn linux_kind(
    appimage: bool,
    flatpak: bool,
    dpkg: bool,
    pacman: bool,
    rpm: bool,
) -> Result<PackageKind, Fixed> {
    if flatpak {
        Err(Fixed::Flatpak)
    } else if appimage {
        Ok(PackageKind::AppImage)
    } else if dpkg {
        Ok(PackageKind::Deb)
    } else if pacman {
        Ok(PackageKind::Pacman)
    } else if rpm {
        Ok(PackageKind::Rpm)
    } else {
        Err(Fixed::NotFromPackage)
    }
}

/// Whether pacman's database lists the `concat` package: a folder named
/// `clipcut-<version>-<release>` under its local store.
fn pacman_has_concat() -> bool {
    std::fs::read_dir("/var/lib/pacman/local").is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.strip_prefix("clipcut-")
                .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        })
    })
}

/// Whether the RPM database lists `concat`. Asked of `rpm` itself, and only
/// where there is a database to ask about.
fn rpm_has_concat() -> bool {
    Path::new("/var/lib/rpm").exists()
        && Command::new("rpm")
            .args(["-q", "concat"])
            .output()
            .is_ok_and(|output| output.status.success())
}

/// One platform's package in a release: what to fetch and what it must
/// hash to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    /// Its file name, `ClipCut-0.2.5-macos-arm64.dmg`.
    pub file: String,
    /// Where to fetch it.
    pub url: String,
    /// Its size, for the progress bar before the server has said.
    pub bytes: u64,
    /// Its SHA-256 as lowercase hex.
    pub sha256: String,
}

/// The name the manifest gives this machine's architecture: the builds
/// say `arm64` for a Mac and `aarch64` everywhere else.
pub fn manifest_arch(os: &str, arch: &str) -> String {
    match (os, arch) {
        ("macos", "aarch64") => "arm64".to_owned(),
        _ => arch.to_owned(),
    }
}

/// The package of `kind` for `os` on `arch` in a release's manifest.
pub fn package_from_manifest(
    json: &str,
    os: &str,
    arch: &str,
    kind: PackageKind,
) -> Result<Package, String> {
    let value: serde_json::Value = serde_json::from_str(json)
        .map_err(|error| format!("the release manifest does not read as JSON: {error}"))?;
    let entry = value
        .get("binaries")
        .and_then(|binaries| binaries.get(os))
        .and_then(|platform| platform.get(manifest_arch(os, arch)))
        .and_then(|machine| machine.get(kind.key()))
        .ok_or_else(|| format!("the release has no {} package for {os} {arch}", kind.key()))?;
    let text = |name: &str| {
        entry
            .get(name)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("the manifest's package has no {name}"))
    };
    let file = text("file")?;
    // The name goes into a path under the app's own folder, and comes off
    // the network: a name with a folder in it is refused, not honoured.
    if file.is_empty() || file.starts_with('.') || file.contains(['/', '\\']) {
        return Err(format!(
            "the manifest names the package {file:?}, which is not a file name"
        ));
    }
    Ok(Package {
        file,
        url: text("url")?,
        bytes: entry
            .get("bytes")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0),
        sha256: text("sha256")?,
    })
}

/// Where a release's manifest is.
pub fn manifest_url(tag: &str) -> String {
    format!("https://github.com/{REPO}/releases/download/{tag}/manifest.json")
}

/// The package of `kind` for this machine in `release`, from its manifest.
pub fn fetch_package(release: &Release, kind: PackageKind) -> Result<Package, String> {
    package_from_manifest(
        &get_text(&manifest_url(&release.tag))?,
        std::env::consts::OS,
        std::env::consts::ARCH,
        kind,
    )
}

/// Which road a package came by, and whether its bytes were (or will
/// be) checked against a SHA-256 before use. The page says this out
/// loud; an unchecked download is never dressed as a checked one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageSource {
    /// The release's `manifest.json` named it, digest included.
    Manifest,
    /// A release asset, with the digest GitHub reports for it.
    AssetVerified,
    /// A release asset GitHub reports no digest for: downloaded as-is.
    AssetUnverified,
}

/// The package for this machine in `release`, by whichever road the
/// release offers: its manifest first when this build was installed
/// from a package the manifest names, and its own assets otherwise -
/// which is the only road ClipCut's releases offer today, and the only
/// one a portable build can take. Returns the package, how it goes in
/// place, and which road it came by.
pub fn fetch_package_any(
    release: &Release,
    installed: Option<PackageKind>,
) -> Result<(Package, PackageKind, PackageSource), String> {
    if let Some(kind) = installed
        && let Ok(package) = fetch_package(release, kind)
    {
        return Ok((package, kind, PackageSource::Manifest));
    }
    let (asset, kind) = best_asset(
        &release.assets,
        std::env::consts::OS,
        std::env::consts::ARCH,
        installed,
    )
    .ok_or_else(|| {
        format!(
            "release {} has no package for {} {} among its {} attached file(s)",
            release.version,
            std::env::consts::OS,
            std::env::consts::ARCH,
            release.assets.len()
        )
    })?;
    let source = if asset.sha256.is_some() {
        PackageSource::AssetVerified
    } else {
        PackageSource::AssetUnverified
    };
    Ok((
        Package {
            file: asset.name.clone(),
            url: asset.url.clone(),
            bytes: asset.bytes,
            sha256: asset.sha256.clone().unwrap_or_default(),
        },
        kind,
        source,
    ))
}

/// The best of a release's `assets` for `os` on `arch`, and how it goes
/// in place. An installer for the kind this build was installed as
/// wins; then any installer for the platform; then an archive or
/// portable build. Assets for another architecture are passed over
/// when the name says so (`arm64`/`aarch64` against `x86_64` and the
/// like); a name that says nothing about architecture is taken as
/// this machine's, which is how the Windows builds are named today.
pub fn best_asset<'a>(
    assets: &'a [Asset],
    os: &str,
    arch: &str,
    installed: Option<PackageKind>,
) -> Option<(&'a Asset, PackageKind)> {
    let mine: Vec<&Asset> = assets
        .iter()
        .filter(|asset| !asset.name.eq_ignore_ascii_case("manifest.json"))
        .filter(|asset| platform_fits(&asset.name, os))
        .filter(|asset| arch_fits(&asset.name, arch))
        .collect();
    // Ranked kinds for the platform, best first.
    let ranked: &[PackageKind] = match os {
        "windows" => &[PackageKind::Setup, PackageKind::Msi, PackageKind::Archive],
        "macos" => &[PackageKind::Dmg, PackageKind::Archive],
        _ => &[
            PackageKind::AppImage,
            PackageKind::Deb,
            PackageKind::Rpm,
            PackageKind::Pacman,
            PackageKind::Archive,
        ],
    };
    let kind_of = |asset: &Asset| asset_kind(&asset.name, os);
    // The kind this build was installed as first, when the release
    // carries one: an .msi install updated by the setup would leave
    // two installs side by side.
    if let Some(wanted) = installed
        && let Some(asset) = mine.iter().find(|asset| kind_of(asset) == Some(wanted))
    {
        return Some((asset, wanted));
    }
    for kind in ranked {
        if let Some(asset) = mine.iter().find(|asset| kind_of(asset) == Some(*kind)) {
            return Some((asset, *kind));
        }
    }
    None
}

/// How an asset file would go in place on `os`, from its name; `None`
/// for a file that is not a package for that platform at all (a
/// checksum list, another platform's build).
fn asset_kind(name: &str, os: &str) -> Option<PackageKind> {
    let lower = name.to_lowercase();
    let archive = lower.ends_with(".zip")
        || lower.ends_with(".tar.gz")
        || lower.ends_with(".tgz")
        || lower.ends_with(".tar.xz")
        || lower.ends_with(".7z");
    match os {
        "windows" => {
            if lower.ends_with(".msi") {
                Some(PackageKind::Msi)
            } else if lower.ends_with(".exe")
                && (lower.contains("setup") || lower.contains("installer"))
            {
                Some(PackageKind::Setup)
            } else if archive || lower.ends_with(".exe") {
                // A bare .exe is the portable app itself: running it
                // would start a second ClipCut, not install this one.
                Some(PackageKind::Archive)
            } else {
                None
            }
        }
        "macos" => {
            if lower.ends_with(".dmg") {
                Some(PackageKind::Dmg)
            } else if archive {
                Some(PackageKind::Archive)
            } else {
                None
            }
        }
        _ => {
            if lower.ends_with(".appimage") {
                Some(PackageKind::AppImage)
            } else if lower.ends_with(".deb") {
                Some(PackageKind::Deb)
            } else if lower.ends_with(".rpm") {
                Some(PackageKind::Rpm)
            } else if lower.ends_with(".pkg.tar.zst") || lower.ends_with(".pkg.tar.xz") {
                Some(PackageKind::Pacman)
            } else if archive {
                Some(PackageKind::Archive)
            } else {
                None
            }
        }
    }
}

/// Whether an asset's name leaves room for this `os`: a name that
/// names another platform - `ClipCut-windows.zip` on a Mac - is not
/// this machine's package however archive-shaped it is, and a name
/// that names no platform is taken as this machine's.
fn platform_fits(name: &str, os: &str) -> bool {
    let lower = name.to_lowercase();
    let named = if lower.contains("windows") || lower.contains("win64") || lower.contains("win32") {
        Some("windows")
    } else if lower.contains("macos") || lower.contains("darwin") || lower.contains("osx") {
        Some("macos")
    } else if lower.contains("linux") {
        Some("linux")
    } else {
        None
    };
    named.is_none_or(|named| named == os)
}

/// Whether an asset's name leaves room for this `arch`: a name that
/// names another architecture is not this machine's package, and a
/// name that names none is taken as this machine's.
fn arch_fits(name: &str, arch: &str) -> bool {
    let lower = name.to_lowercase();
    let named: &[&str] = if lower.contains("aarch64") || lower.contains("arm64") {
        &["aarch64"]
    } else if lower.contains("x86_64") || lower.contains("x64") || lower.contains("amd64") {
        &["x86_64"]
    } else if lower.contains("armv7") || lower.contains("armhf") {
        &["arm"]
    } else {
        return true;
    };
    named.contains(&arch)
}

/// Where packages are downloaded to.
pub fn folder(dirs: &AppDirs) -> PathBuf {
    dirs.data.join("updates")
}

/// Fetches `package` into `folder` and checks it against its digest,
/// reporting `(received, total)` bytes as it goes and ending with
/// [`Halt::Cancelled`] when `cancel` is set. One package at a time:
/// whatever an earlier switch left in the folder goes first, but a partial
/// of this same package stays and is resumed.
pub fn download_package(
    package: &Package,
    folder: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<PathBuf, Halt> {
    std::fs::create_dir_all(folder)
        .map_err(|error| format!("could not create {}: {error}", folder.display()))?;
    let partial = folder.join(format!("{}.part", package.file));
    let done = folder.join(&package.file);
    if let Ok(entries) = std::fs::read_dir(folder) {
        for path in entries.flatten().map(|entry| entry.path()) {
            if path != partial {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    models::download(&package.url, &partial, package.bytes, cancel, progress)?;
    // An empty digest is a package nobody vouched for - a release asset
    // GitHub reports none for. It is kept as downloaded, and the caller
    // says it was not checked (see [`PackageSource`]); inventing a
    // check here would be the one dishonest outcome.
    if !package.sha256.is_empty()
        && let Err(error) = models::verify(&partial, &package.sha256)
    {
        let _ = std::fs::remove_file(&partial);
        return Err(Halt::Failed(error));
    }
    std::fs::rename(&partial, &done)
        .map_err(|error| format!("could not write {}: {error}", done.display()))?;
    Ok(done)
}

/// What [`install`] did, which decides what the app does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Installed {
    /// The installer is running: the app closes so it can finish.
    InstallerRunning,
    /// The new build is in this one's place: the app closes and
    /// [`relaunch`] starts it.
    Replaced,
    /// The package is open in the desktop's installer: the person finishes
    /// there and starts the app again.
    Opened,
}

/// Puts `package`, a file of `kind` already checked against its digest, in
/// this build's place.
pub fn install(package: &Path, kind: PackageKind) -> Result<Installed, String> {
    match kind {
        PackageKind::Setup => {
            // Silent, and Inno closes any ClipCut still holding files
            // itself: the app quits right after this returns, but the
            // close-apps page must never be the person's job.
            Command::new(package)
                .args([
                    "/VERYSILENT",
                    "/SUPPRESSMSGBOXES",
                    "/NORESTART",
                    "/CLOSEAPPLICATIONS",
                    "/FORCECLOSEAPPLICATIONS",
                ])
                .spawn()
                .map_err(|error| format!("could not start {}: {error}", package.display()))?;
            Ok(Installed::InstallerRunning)
        }
        // msiexec asks for the elevation a per-machine package needs, and
        // the package's MajorUpgrade takes the old version out.
        PackageKind::Msi => {
            Command::new("msiexec")
                .arg("/i")
                .arg(package)
                .args(["/quiet", "/norestart"])
                .spawn()
                .map_err(|error| format!("could not start msiexec: {error}"))?;
            Ok(Installed::InstallerRunning)
        }
        PackageKind::Dmg => replace_from_dmg(package),
        PackageKind::AppImage => replace_appimage(package),
        PackageKind::Deb | PackageKind::Rpm | PackageKind::Pacman => {
            run(Command::new("xdg-open").arg(package))?;
            Ok(Installed::Opened)
        }
        // Nothing to run that replaces this build: the folder it was
        // downloaded into is opened with the file in it, and the
        // person unpacks or runs it themselves. The caller says so.
        PackageKind::Archive => {
            let folder = package.parent().unwrap_or(package);
            // explorer answers 1 even when it opened the folder, so
            // it is started and let go rather than run to its end.
            #[cfg(target_os = "windows")]
            detach(Command::new("explorer").arg(folder))?;
            #[cfg(target_os = "macos")]
            run(Command::new("open").arg(folder))?;
            #[cfg(not(any(target_os = "windows", target_os = "macos")))]
            run(Command::new("xdg-open").arg(folder))?;
            Ok(Installed::Opened)
        }
    }
}

/// The `.app` this process runs from, or `None` for a bare binary.
fn own_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    exe.ancestors()
        .find(|path| path.extension().is_some_and(|extension| extension == "app"))
        .map(Path::to_path_buf)
}

/// Mounts the image, copies the app out of it over this one's bundle, and
/// unmounts. A process not running from a bundle - a build from the tree -
/// gets the image opened in the Finder instead, to drag from as always;
/// so does one whose bundle could not be replaced, with the reason.
fn replace_from_dmg(dmg: &Path) -> Result<Installed, String> {
    let Some(bundle) = own_bundle() else {
        run(Command::new("open").arg(dmg))?;
        return Ok(Installed::Opened);
    };
    let mount = std::env::temp_dir().join(format!("clipcut-update-{}", std::process::id()));
    run(Command::new("hdiutil")
        .args([
            "attach",
            "-nobrowse",
            "-readonly",
            "-noverify",
            "-mountpoint",
        ])
        .arg(&mount)
        .arg(dmg))?;
    let swapped = swap_bundle(&mount, &bundle);
    let _ = run(Command::new("hdiutil")
        .arg("detach")
        .arg(&mount)
        .arg("-quiet"));
    match swapped {
        Ok(()) => Ok(Installed::Replaced),
        Err(error) => {
            let _ = run(Command::new("open").arg(dmg));
            Err(error)
        }
    }
}

/// The app in `mount` copied beside `bundle`, then swapped in; the old
/// bundle is put back if the swap fails halfway.
fn swap_bundle(mount: &Path, bundle: &Path) -> Result<(), String> {
    let fresh = std::fs::read_dir(mount)
        .map_err(|error| format!("could not read the disk image: {error}"))?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|extension| extension == "app"))
        .ok_or_else(|| "the disk image holds no app".to_owned())?;
    let staged = bundle.with_extension("app.new");
    let retired = bundle.with_extension("app.old");
    let _ = std::fs::remove_dir_all(&staged);
    let _ = std::fs::remove_dir_all(&retired);
    // ditto, not a copy of our own: it keeps the bundle's signature,
    // its links and its resource forks as the Finder would.
    run(Command::new("ditto").arg(&fresh).arg(&staged))?;
    std::fs::rename(bundle, &retired)
        .map_err(|error| format!("could not move {} aside: {error}", bundle.display()))?;
    if let Err(error) = std::fs::rename(&staged, bundle) {
        let _ = std::fs::rename(&retired, bundle);
        let _ = std::fs::remove_dir_all(&staged);
        return Err(format!("could not put the new app in place: {error}"));
    }
    let _ = std::fs::remove_dir_all(&retired);
    // The bundle came off the network, and Gatekeeper would refuse an
    // unsigned one for that - the README's own advice for a first install.
    let _ = run(Command::new("xattr")
        .args(["-dr", "com.apple.quarantine"])
        .arg(bundle));
    Ok(())
}

/// Writes the new AppImage over the file this one was started from, which
/// the environment names; the launcher entries that point at it keep
/// working.
fn replace_appimage(package: &Path) -> Result<Installed, String> {
    let target = std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .ok_or_else(|| "this is not running as an AppImage".to_owned())?;
    let mut staged = target.clone().into_os_string();
    staged.push(".new");
    let staged = PathBuf::from(staged);
    std::fs::copy(package, &staged)
        .map_err(|error| format!("could not write {}: {error}", staged.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))
            .map_err(|error| format!("could not mark {} executable: {error}", staged.display()))?;
    }
    std::fs::rename(&staged, &target)
        .map_err(|error| format!("could not replace {}: {error}", target.display()))?;
    Ok(Installed::Replaced)
}

/// Starts the build now in place a moment from now, so the caller can quit
/// first. Nothing on Windows, where the installer offers to start the app
/// itself.
pub fn relaunch() -> Result<(), String> {
    if cfg!(target_os = "macos") {
        let bundle = own_bundle().ok_or_else(|| "not running from an app bundle".to_owned())?;
        detach(
            Command::new("sh")
                .args(["-c", "sleep 1; open -n \"$0\""])
                .arg(bundle),
        )
    } else if cfg!(target_os = "linux") {
        let target = std::env::var_os("APPIMAGE")
            .map(PathBuf::from)
            .or_else(|| std::env::current_exe().ok())
            .ok_or_else(|| "could not tell what to start".to_owned())?;
        detach(
            Command::new("sh")
                .args(["-c", "sleep 1; exec \"$0\""])
                .arg(target),
        )
    } else {
        Ok(())
    }
}

/// Starts this build again, on `project` when one was open, so a setting
/// read only at launch - drawing on the GPU or in software - takes hold.
/// The caller saves, closes the project and quits; the new process opens
/// it once this one has let go of its lock. A Mac's app is started from
/// its bundle, so the Dock shows the one ClipCut; a build from the tree,
/// Linux and Windows start the executable itself. Nothing on a phone.
pub fn restart(project: Option<&Path>) -> Result<(), String> {
    if cfg!(target_os = "android") {
        return Err("a phone's app is started from its launcher".to_owned());
    }
    let mut args: Vec<std::ffi::OsString> = Vec::new();
    if let Some(project) = project {
        args.push("--project".into());
        args.push(project.into());
    }
    if cfg!(target_os = "macos")
        && let Some(bundle) = own_bundle()
    {
        return detach(
            Command::new("sh")
                .args(["-c", "sleep 1; exec open -n \"$0\" --args \"$@\""])
                .arg(bundle)
                .args(&args),
        );
    }
    let target = std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok())
        .ok_or_else(|| "could not tell what to start".to_owned())?;
    if cfg!(windows) {
        // The project is saved and its lock let go before this is called,
        // so the new window can open it straight away.
        return detach(Command::new(target).args(&args));
    }
    detach(
        Command::new("sh")
            .args(["-c", "sleep 1; exec \"$0\" \"$@\""])
            .arg(target)
            .args(&args),
    )
}

/// Runs a command to its end and reads its failure off standard error.
fn run(command: &mut Command) -> Result<(), String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let output = command
        .output()
        .map_err(|error| format!("could not run {program}: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    let said = said.trim();
    Err(if said.is_empty() {
        format!("{program} failed ({})", output.status)
    } else {
        format!("{program} failed: {said}")
    })
}

/// Starts a command and lets it go, with no pipes back to this process.
fn detach(command: &mut Command) -> Result<(), String> {
    let program = command.get_program().to_string_lossy().into_owned();
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("could not start {program}: {error}"))
}

/// One GET, read whole as text. GitHub wants a user agent and says so with
/// a 403 otherwise.
fn get_text(url: &str) -> Result<String, String> {
    let agent = format!("ClipCut/{}", Version::current());
    let response = crate::net::get(
        url,
        std::time::Duration::from_secs(20),
        std::time::Duration::from_secs(30),
        crate::net::Trust::Shipped,
        &|request| {
            request
                .set("User-Agent", &agent)
                .set("Accept", "application/vnd.github+json")
        },
    )
    .map_err(|failure| {
        let crate::net::Failure {
            error,
            cause,
            proxy,
        } = *failure;
        match error {
            ureq::Error::Status(code, response) => {
                let body = response.into_string().unwrap_or_default();
                let said = serde_json::from_str::<serde_json::Value>(&body)
                    .map(|value| github_message(&value))
                    .unwrap_or_else(|_| body.chars().take(200).collect());
                format!("{url} answered {code}: {said}")
            }
            other => {
                let through = proxy
                    .map(|proxy| format!(" (through the proxy {proxy})"))
                    .unwrap_or_default();
                format!(
                    "{url} did not answer: {}{through}: {other}",
                    cause.describe()
                )
            }
        }
    })?;
    response
        .into_string()
        .map_err(|error| format!("{url} was cut short: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_reads_a_tag_and_orders_by_its_numbers() {
        assert_eq!(Version::parse("v0.2.5"), Some(Version::new(0, 2, 5)));
        assert_eq!(Version::parse("0.2.5"), Some(Version::new(0, 2, 5)));
        assert_eq!(Version::parse(" v1.0.0 "), Some(Version::new(1, 0, 0)));
        for not_a_release in ["v0.3.0-beta.1", "nightly", "0", "0.2.5.1", "", "v"] {
            assert_eq!(Version::parse(not_a_release), None, "{not_a_release:?}");
        }
        // By number, not by text: ten comes after nine.
        assert!(Version::new(0, 2, 10) > Version::new(0, 2, 9));
        assert!(Version::new(0, 3, 0) > Version::new(0, 2, 99));
        assert!(Version::new(1, 0, 0) > Version::new(0, 9, 9));
        assert_eq!(Version::new(0, 2, 5).to_string(), "0.2.5");
        assert_eq!(Version::new(0, 2, 5).tag(), "v0.2.5");
        // Versioning restarted at 0.011, the first in-app-update build.
        assert_eq!(Version::current(), Version::new(0, 15, 0));
    }

    #[test]
    fn legacy_releases_are_never_offered_after_the_restart() {
        // The legacy public release sorts above 0.011 but must not be
        // offered as an update to it.
        assert!(!Version::new(0, 2, 13).offerable());
        assert!(!Version::new(0, 2, 5).offerable());
        assert!(!Version::new(0, 10, 0).offerable());
        // New-scheme releases from 0.011 on are offerable, and the
        // next one is newer than the running build; itself is not.
        assert!(Version::new(0, 11, 0).offerable());
        assert!(Version::new(0, 12, 0).offerable());
        assert!(Version::new(0, 12, 0) > Version::new(0, 11, 0));
        assert_eq!(
            Version::new(0, 11, 0).cmp(&Version::new(0, 11, 0)),
            std::cmp::Ordering::Equal
        );
    }

    const RELEASES: &str = r#"[
        {"tag_name": "nightly", "draft": false, "prerelease": true, "published_at": "2026-10-03T01:00:00Z"},
        {"tag_name": "v0.013", "draft": true, "prerelease": false, "published_at": null},
        {"tag_name": "v0.3.0-beta.1", "draft": false, "prerelease": true, "published_at": "2026-10-02T12:00:00Z"},
        {"tag_name": "v0.011", "draft": false, "prerelease": false, "published_at": "2026-09-28T09:30:00Z"},
        {"tag_name": "v0.012", "draft": false, "prerelease": false, "published_at": "2026-10-01T17:34:02Z"},
        {"tag_name": "v0.2.13", "draft": false, "prerelease": false, "published_at": "2026-09-24T17:34:02Z"},
        {"tag_name": "v0.012", "draft": false, "prerelease": false, "published_at": "2026-10-01T17:34:02Z"}
    ]"#;

    #[test]
    fn the_list_keeps_stable_offerable_releases_newest_first() {
        let releases = releases_from_json(RELEASES).expect("reads");
        let versions: Vec<String> = releases
            .iter()
            .map(|release| release.version.to_string())
            .collect();
        // Legacy v0.2.13 is left out despite sorting highest.
        assert_eq!(versions, ["0.012", "0.011"]);
        assert_eq!(releases[0].tag, "v0.012");
        assert_eq!(releases[0].published, "2026-10-01");
        assert_eq!(releases[1].published, "2026-09-28");
        assert!(releases_from_json("[]").expect("reads").is_empty());
    }

    #[test]
    fn a_refusal_from_github_is_read_out_in_its_own_words() {
        let error = releases_from_json(r#"{"message": "API rate limit exceeded for 1.2.3.4."}"#)
            .expect_err("refused");
        assert!(error.contains("rate limit"), "{error}");
        assert!(releases_from_json("not json").is_err());
    }

    #[test]
    fn standing_says_where_this_build_sits() {
        let releases = releases_from_json(RELEASES).expect("reads");
        assert_eq!(
            standing(Version::new(0, 11, 0), &releases),
            Standing::Behind(Version::new(0, 12, 0))
        );
        assert_eq!(
            standing(Version::new(0, 12, 0), &releases),
            Standing::Latest
        );
        assert_eq!(standing(Version::new(0, 13, 0), &releases), Standing::Ahead);
        assert_eq!(standing(Version::new(0, 2, 6), &[]), Standing::NoReleases);
    }

    const MANIFEST: &str = r#"{
        "schema": 2, "version": "0.2.6", "tag": "v0.2.6",
        "binaries": {
            "macos": {"arm64": {"dmg": {"file": "ClipCut-0.2.6-macos-arm64.dmg", "url": "https://example.test/arm64.dmg", "bytes": 59456586, "sha256": "26cc"}}},
            "linux": {"x86_64": {"appimage": {"file": "ClipCut-0.2.6-linux-x86_64.AppImage", "url": "https://example.test/x.AppImage", "bytes": 1, "sha256": "5c75"},
                                 "deb": {"file": "../evil.deb", "url": "https://example.test/evil", "bytes": 1, "sha256": "00"}}},
            "windows": {"aarch64": {"setup": {"file": "ClipCut-0.2.6-windows-aarch64-setup.exe", "url": "https://example.test/setup.exe", "sha256": "7042"}}}
        }
    }"#;

    #[test]
    fn the_package_is_found_by_platform_architecture_and_kind() {
        let mac =
            package_from_manifest(MANIFEST, "macos", "aarch64", PackageKind::Dmg).expect("a Mac's");
        assert_eq!(mac.file, "ClipCut-0.2.6-macos-arm64.dmg");
        assert_eq!(mac.bytes, 59456586);
        assert_eq!(mac.sha256, "26cc");
        let appimage = package_from_manifest(MANIFEST, "linux", "x86_64", PackageKind::AppImage)
            .expect("an AppImage");
        assert_eq!(appimage.url, "https://example.test/x.AppImage");
        // A size the manifest leaves out is zero, not a refusal.
        let setup = package_from_manifest(MANIFEST, "windows", "aarch64", PackageKind::Setup)
            .expect("an installer");
        assert_eq!(setup.bytes, 0);
        let missing = package_from_manifest(MANIFEST, "windows", "x86_64", PackageKind::Setup)
            .expect_err("no x86_64 Windows build in this manifest");
        assert!(
            missing.contains("no setup package for windows x86_64"),
            "{missing}"
        );
        // A file name with a folder in it is not a file name.
        let evil = package_from_manifest(MANIFEST, "linux", "x86_64", PackageKind::Deb)
            .expect_err("refused");
        assert!(evil.contains("not a file name"), "{evil}");
    }

    #[test]
    fn the_manifest_names_a_mac_arm64_and_everything_else_aarch64() {
        assert_eq!(manifest_arch("macos", "aarch64"), "arm64");
        assert_eq!(manifest_arch("macos", "x86_64"), "x86_64");
        assert_eq!(manifest_arch("linux", "aarch64"), "aarch64");
        assert_eq!(manifest_arch("windows", "aarch64"), "aarch64");
    }

    #[test]
    fn a_linux_install_is_told_by_what_is_on_the_machine() {
        assert_eq!(
            linux_kind(true, false, false, false, false),
            Ok(PackageKind::AppImage)
        );
        assert_eq!(
            linux_kind(false, false, true, false, false),
            Ok(PackageKind::Deb)
        );
        assert_eq!(
            linux_kind(false, false, false, true, false),
            Ok(PackageKind::Pacman)
        );
        assert_eq!(
            linux_kind(false, false, false, false, true),
            Ok(PackageKind::Rpm)
        );
        // A Flatpak is a Flatpak whatever else the environment says.
        assert_eq!(
            linux_kind(true, true, true, false, false),
            Err(Fixed::Flatpak)
        );
        assert_eq!(
            linux_kind(false, false, false, false, false),
            Err(Fixed::NotFromPackage)
        );
        // The setup's uninstaller wins even under Program Files,
        // where an administrator's run of the setup also puts it; the .msi
        // is the Program Files install without one; the portable zip is
        // neither.
        assert_eq!(windows_kind(true, false), Ok(PackageKind::Setup));
        assert_eq!(windows_kind(true, true), Ok(PackageKind::Setup));
        assert_eq!(windows_kind(false, true), Ok(PackageKind::Msi));
        assert_eq!(windows_kind(false, false), Err(Fixed::NotFromPackage));
        for kind in [
            PackageKind::Dmg,
            PackageKind::Setup,
            PackageKind::Msi,
            PackageKind::AppImage,
            PackageKind::Deb,
            PackageKind::Rpm,
            PackageKind::Pacman,
            PackageKind::Archive,
        ] {
            assert!(!kind.key().is_empty());
        }
        assert_eq!(
            manifest_url("v0.2.6"),
            "https://github.com/bywanOS/ClipCut/releases/download/v0.2.6/manifest.json"
        );
    }

    #[test]
    fn assets_are_read_with_their_digests_and_unsafe_names_dropped() {
        let json = r#"[{
            "tag_name": "v0.011", "draft": false, "prerelease": false,
            "published_at": "2026-12-07T00:00:00Z",
            "assets": [
                {"name": "ClipCut-0.011-windows-x86_64-setup.exe",
                 "browser_download_url": "https://example.test/setup.exe",
                 "size": 90000000,
                 "digest": "sha256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"},
                {"name": "ClipCut-0.011-windows.zip",
                 "browser_download_url": "https://example.test/win.zip",
                 "size": 80000000},
                {"name": "../evil.exe",
                 "browser_download_url": "https://example.test/evil.exe",
                 "size": 1, "digest": "sha256:not-hex"}
            ]
        }]"#;
        let releases = releases_from_json(json).expect("reads");
        assert_eq!(releases.len(), 1);
        let assets = &releases[0].assets;
        assert_eq!(assets.len(), 2, "the unsafe name is dropped");
        assert_eq!(assets[0].bytes, 90000000);
        assert_eq!(
            assets[0].sha256.as_deref(),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
        assert_eq!(assets[1].sha256, None, "no digest reported, none invented");
    }

    #[test]
    fn the_best_windows_asset_is_the_setup_then_msi_then_archive() {
        let asset = |name: &str| Asset {
            name: name.to_owned(),
            url: format!("https://example.test/{name}"),
            bytes: 1,
            sha256: None,
        };
        let all = vec![
            asset("ClipCut-windows.zip"),
            asset("ClipCut-windows-x86_64.msi"),
            asset("ClipCut-windows-arm64-setup.exe"),
            asset("ClipCut-windows-x86_64-setup.exe"),
            asset("checksums.txt"),
        ];
        let (picked, kind) = best_asset(&all, "windows", "x86_64", None).expect("a package");
        assert_eq!(picked.name, "ClipCut-windows-x86_64-setup.exe");
        assert_eq!(kind, PackageKind::Setup);
        // Installed from the .msi, the .msi wins over the setup.
        let (picked, kind) =
            best_asset(&all, "windows", "x86_64", Some(PackageKind::Msi)).expect("a package");
        assert_eq!(picked.name, "ClipCut-windows-x86_64.msi");
        assert_eq!(kind, PackageKind::Msi);
        // A portable build with only a zip and a bare exe on offer
        // takes the archive road, never runs the bare exe as an
        // installer.
        let portable = vec![asset("clipcut.exe"), asset("ClipCut-windows.zip")];
        let (_, kind) = best_asset(&portable, "windows", "x86_64", None).expect("a package");
        assert_eq!(kind, PackageKind::Archive);
        // Nothing for the platform is nothing, not a guess.
        assert!(best_asset(&all, "macos", "aarch64", None).is_none());
        let mac = vec![asset("ClipCut-macos-arm64.dmg"), asset("ClipCut-macos.zip")];
        let (_, kind) = best_asset(&mac, "macos", "aarch64", None).expect("a package");
        assert_eq!(kind, PackageKind::Dmg);
    }

    #[test]
    fn the_updates_folder_hangs_off_the_data_directory() {
        let dirs = AppDirs::under(Path::new("/tmp/clipcut-updates-test"));
        assert_eq!(
            folder(&dirs),
            Path::new("/tmp/clipcut-updates-test/updates")
        );
    }
}
