// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! Reading ClipCut's own environment variables.
//!
//! Every variable ClipCut reads is named `CLIPCUT_*`. The app used to be
//! called Concat, and setups from then may still set `CONCAT_*`, so a read
//! that finds no `CLIPCUT_*` value falls back to the old name rather than
//! silently ignoring what a person configured. New documentation and
//! scripts use the new name only.

use std::ffi::OsString;

/// The old-brand spelling of a `CLIPCUT_*` variable, if it has one.
fn legacy(name: &str) -> Option<String> {
    name.strip_prefix("CLIPCUT_")
        .map(|rest| format!("CONCAT_{rest}"))
}

/// Like [`std::env::var`], with the `CONCAT_*` fallback described above.
pub fn var(name: &str) -> Result<String, std::env::VarError> {
    match std::env::var(name) {
        Err(std::env::VarError::NotPresent) => match legacy(name) {
            Some(old) => std::env::var(old),
            None => Err(std::env::VarError::NotPresent),
        },
        found => found,
    }
}

/// Like [`std::env::var_os`], with the `CONCAT_*` fallback described above.
pub fn var_os(name: &str) -> Option<OsString> {
    std::env::var_os(name).or_else(|| legacy(name).and_then(std::env::var_os))
}

/// Copies a `CONCAT_*` value onto its `CLIPCUT_*` name when only the old
/// spelling is set, for readers that cannot fall back themselves - clap's
/// `env = "..."` argument attribute, for one. Call before anything reads
/// the variable, ideally before other threads start.
pub fn adopt_legacy(name: &str) {
    if std::env::var_os(name).is_none()
        && let Some(value) = legacy(name).and_then(std::env::var_os)
    {
        // SAFETY: callers run this at process start, before spawning the
        // threads that might read the environment concurrently.
        unsafe { std::env::set_var(name, value) };
    }
}

#[cfg(test)]
mod tests {
    use super::legacy;

    #[test]
    fn only_clipcut_names_have_a_legacy_spelling() {
        assert_eq!(legacy("CLIPCUT_LOG").as_deref(), Some("CONCAT_LOG"));
        assert_eq!(legacy("HOME"), None);
        assert_eq!(legacy("CONCAT_LOG"), None);
    }
}
