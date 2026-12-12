//! Mirage entry point.
//!
//! Phase 0 keeps this to argument handling so the workspace compiles before the
//! shell exists. `mirage-ui` takes over window creation and the event loop.

use std::process::ExitCode;

const HELP: &str = "\
Mirage — a pure-Rust, zero-Chromium web browser

USAGE:
    mirage [OPTIONS] [URL]

OPTIONS:
    -h, --help            Print this help
    -V, --version         Print version
        --private         Start with a burn (ephemeral) tab
        --container <ID>  Open the URL in a specific identity container
        --zen             Start in Zen Mode
        --headless        Run without a window (engine only)
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{HELP}");
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "-V" || a == "--version") {
        println!("mirage {}", mirage_core::VERSION);
        return ExitCode::SUCCESS;
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "mirage=info,mirage_engine=info".into()),
        )
        .init();

    let url = args
        .iter()
        .find(|a| !a.starts_with('-') && a.contains('.') || a.starts_with("http"))
        .cloned();

    tracing::info!(version = mirage_core::VERSION, ?url, "starting mirage");
    eprintln!("mirage: shell not yet wired (Phase 0 scaffold)");
    ExitCode::SUCCESS
}
