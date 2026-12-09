// SPDX-License-Identifier: AGPL-3.0-or-later

#![forbid(unsafe_code)]

mod backend;
mod cli;
mod config;
mod host;
mod image;
mod provision;

use std::process::ExitCode;

fn main() -> ExitCode {
    match cli::run() {
        Ok(0) => ExitCode::SUCCESS,
        Ok(code) => ExitCode::from((code & 0xff) as u8),
        Err(error) => {
            eprintln!("coastnet: error: {error:#}");
            ExitCode::FAILURE
        }
    }
}
