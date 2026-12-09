// Runs before Hodie is compiled.

/// Settings that are built into the app (see `.env.example`).
const BUILT_IN: [&str; 3] = ["HODIE_GOOGLE_CLIENT_ID", "HODIE_GOOGLE_CLIENT_SECRET", "HODIE_UPDATER_PUBKEY"];

fn main() {
    // Rebuild when these change, whether they come from the environment
    // (as in the release workflow) or from the .env file (local builds).
    for name in BUILT_IN {
        println!("cargo:rerun-if-env-changed={name}");
    }
    println!("cargo:rerun-if-changed=../.env");

    // Values from .env, for anything not already set in the environment.
    if let Ok(text) = std::fs::read_to_string("../.env") {
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else { continue };
            let (key, value) = (key.trim(), value.trim().trim_matches('"'));
            if BUILT_IN.contains(&key) && std::env::var_os(key).is_none() && !value.is_empty() {
                println!("cargo:rustc-env={key}={value}");
            }
        }
    }

    tauri_build::build()
}
