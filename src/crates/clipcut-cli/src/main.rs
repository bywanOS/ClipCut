// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! The `clipcut-cli` program: a thin shell over the library, which the
//! `clipcut` window binary also runs for its `mix` and `render` commands.

fn main() {
    std::process::exit(clipcut_cli::run(std::env::args_os().skip(1).collect()));
}
