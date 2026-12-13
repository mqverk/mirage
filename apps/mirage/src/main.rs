//! Mirage entry point.
//!
//! Parses the CLI, then hands off to [`mirage_ui::run`], which creates the winit
//! window, the Servo engine and the frame loop. `--headless` runs the same engine
//! with no window and exits once the page has loaded.

use std::process::ExitCode;

use mirage_ui::LaunchOptions;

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

/// What the CLI asked for, before validation.
#[derive(Debug, Default)]
struct Args {
    private: bool,
    container: Option<String>,
    zen: bool,
    headless: bool,
    url: Option<String>,
}

/// Why parsing failed.
#[derive(Debug)]
enum ArgError {
    MissingValue(&'static str),
    Unknown(String),
}

impl std::fmt::Display for ArgError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingValue(flag) => write!(f, "{flag} needs a value"),
            Self::Unknown(flag) => write!(f, "unknown option: {flag}"),
        }
    }
}

fn parse(args: impl IntoIterator<Item = String>) -> Result<Args, ArgError> {
    let mut parsed = Args::default();
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--private" => parsed.private = true,
            "--zen" => parsed.zen = true,
            "--headless" => parsed.headless = true,
            "--container" => {
                let value = iter.next().ok_or(ArgError::MissingValue("--container"))?;
                parsed.container = Some(value);
            }
            other if other.starts_with("--container=") => {
                parsed.container = Some(other["--container=".len()..].to_string());
            }
            other if other.starts_with('-') => return Err(ArgError::Unknown(other.to_string())),
            other => {
                if parsed.url.is_none() {
                    parsed.url = Some(other.to_string());
                }
            }
        }
    }
    Ok(parsed)
}

fn main() -> ExitCode {
    // Servo pulls in both `aws-lc-rs` and `ring` through its TLS stack, so
    // rustls cannot pick a process-level CryptoProvider on its own and panics
    // inside the resource manager on the first HTTPS fetch. Pick one here,
    // before any engine thread starts.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    let raw: Vec<String> = std::env::args().skip(1).collect();

    if raw.iter().any(|a| a == "-h" || a == "--help") {
        print!("{HELP}");
        return ExitCode::SUCCESS;
    }
    if raw.iter().any(|a| a == "-V" || a == "--version") {
        println!("mirage {}", mirage_core::VERSION);
        return ExitCode::SUCCESS;
    }

    let args = match parse(raw) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("mirage: {error}");
            eprint!("{HELP}");
            return ExitCode::from(2);
        }
    };

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "mirage=info,mirage_engine=info,mirage_ui=info".into()),
        )
        .init();

    tracing::info!(
        version = mirage_core::VERSION,
        headless = args.headless,
        private = args.private,
        zen = args.zen,
        ?args.container,
        ?args.url,
        "starting mirage"
    );

    let options = LaunchOptions {
        private: args.private,
        container: args.container,
        zen: args.zen,
        headless: args.headless,
        url: args.url,
    };

    match mirage_ui::run(options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("mirage: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn parses_flags_and_url() {
        let parsed = parse(args(&["--private", "--zen", "example.com"])).unwrap();
        assert!(parsed.private);
        assert!(parsed.zen);
        assert!(!parsed.headless);
        assert_eq!(parsed.url.as_deref(), Some("example.com"));
    }

    #[test]
    fn parses_container_both_forms() {
        assert_eq!(
            parse(args(&["--container", "ctr-4"]))
                .unwrap()
                .container
                .as_deref(),
            Some("ctr-4")
        );
        assert_eq!(
            parse(args(&["--container=ctr-9"]))
                .unwrap()
                .container
                .as_deref(),
            Some("ctr-9")
        );
    }

    #[test]
    fn container_without_value_is_an_error() {
        assert!(matches!(
            parse(args(&["--container"])),
            Err(ArgError::MissingValue("--container"))
        ));
    }

    #[test]
    fn unknown_flag_is_an_error() {
        assert!(matches!(
            parse(args(&["--nope"])),
            Err(ArgError::Unknown(_))
        ));
    }

    #[test]
    fn first_positional_wins() {
        let parsed = parse(args(&["a.example", "b.example"])).unwrap();
        assert_eq!(parsed.url.as_deref(), Some("a.example"));
    }
}
