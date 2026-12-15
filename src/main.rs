//! Runs the Rust application directly on the machine's native backend.

#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

#[cfg(target_os = "linux")]
use nsh_platform_linux as platform;
#[cfg(target_os = "macos")]
use nsh_platform_macos as platform;
#[cfg(target_os = "windows")]
use nsh_platform_windows as platform;

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn main() -> impl std::process::Termination {
    // Cap `tungstenite` at Warn by default so WebSocket handshake URIs/headers containing
    // session tokens are never leaked to debug/trace logs unless explicitly requested.
    let mut logger = env_logger::Builder::from_default_env();
    let explicit_tungstenite = std::env::var("RUST_LOG")
        .ok()
        .is_some_and(|val| val.contains("tungstenite"));
    if !explicit_tungstenite {
        logger.filter_module("tungstenite", log::LevelFilter::Warn);
    }
    logger.init();
    #[cfg(target_os = "windows")]
    platform::set_components(nsh_app_remux::__nsh_native_components_windows);
    platform::run_app(
        platform::AppSource::Rust(platform::Root::of::<nsh_app_remux::App>()),
        platform::AppOptions {
            title: "Remux".to_owned(),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            app_id: "com.example.remux".to_owned(),
            size: (480, 640),
            ..Default::default()
        },
    )
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
compile_error!(
    "Run this binary on macOS, Windows or Linux; use the TSX entry with nsh run for iOS and Android."
);
