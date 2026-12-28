//! Minimal pure-Rust release checksum signing tool for CI (avoids linking C++ deps from `wt-dds`).

use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.as_slice() {
        [cmd, folder] if cmd == "sign" => sign(Path::new(folder)),
        [cmd, folder] if cmd == "verify" => verify(Path::new(folder)),
        _ => Err("usage: wt-update-sign <sign|verify> <folder>".to_string()),
    };

    match result {
        Ok(msg) => {
            println!("{msg}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn sign(folder: &Path) -> Result<String, String> {
    let secret = std::env::var(wt_updater::keygen::KEY_ENV).map_err(|_| {
        format!(
            "environment variable `{}` is not set",
            wt_updater::keygen::KEY_ENV
        )
    })?;
    let pub_key = wt_updater::keygen::sign_folder(folder, &secret)?;
    Ok(format!(
        "{}/{} written (public key {pub_key})",
        folder.display(),
        wt_updater::SIG_FILE
    ))
}

fn verify(folder: &Path) -> Result<String, String> {
    let report = wt_updater::keygen::verify_folder(folder, wt_updater::UPDATE_PUBLIC_KEYS)?;
    Ok(format!("{} verified ({report})", wt_updater::SIG_FILE))
}
