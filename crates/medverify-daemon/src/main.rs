#![forbid(unsafe_code)]

use medverify_daemon::config::Config;
use medverify_daemon::engine::Engine;
use medverify_daemon::server::Daemon;
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: medverify-daemon [check-config] --config FILE";

fn run() -> Result<(), String> {
    let mut args = std::env::args_os().skip(1);
    let mut check_only = false;
    let mut config = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("check-config") if !check_only && config.is_none() => check_only = true,
            Some("--config") if config.is_none() => {
                config = Some(PathBuf::from(args.next().ok_or(USAGE)?));
            }
            _ => return Err(USAGE.to_owned()),
        }
    }
    let config = Config::load(&config.ok_or(USAGE)?).map_err(|error| error.to_string())?;
    let key = config.signing_key().map_err(|error| error.to_string())?;
    let engine = Engine::load(&config.index_dir, &config.icd10_set, &config.quarter)
        .map_err(|error| format!("could not load the verification tables: {error}"))?;
    // The verifying key is public; receipt readers need it from a channel they trust.
    println!(
        "medverify-daemon public key {}",
        hex::encode(key.verifying_key().to_bytes())
    );
    if check_only {
        // The audit root gets the same policy the daemon applies before serving.
        medverify_daemon::audit::check_root(&config.audit_dir)
            .map_err(|error| format!("the audit directory is not usable: {error}"))?;
        println!(
            "configuration valid; diagnostic level {}",
            config.level.as_str()
        );
        return Ok(());
    }
    Daemon {
        config,
        engine,
        key,
    }
    .run()
    .map_err(|error| format!("could not serve: {error}"))
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("medverify-daemon: {message}");
            ExitCode::FAILURE
        }
    }
}
