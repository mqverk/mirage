//! # mirage-core
//!
//! Platform-independent contracts shared by every Mirage crate and by all three
//! shipping targets (Linux, Windows, Android).
//!
//! Nothing in this crate may depend on a windowing system, a GPU, or a network
//! stack. It is pure data + traits so that `mirage-engine`, `mirage-ui`,
//! `mirage-net`, `mirage-dl`, `mirage-extras` and the Android JNI layer can all
//! agree on one vocabulary.
//!
//! ## Layering
//!
//! ```text
//! mirage-core  (this crate: ids, traits, events, errors)
//!    ^        ^          ^           ^            ^
//!    |        |          |           |            |
//! engine    net      profiles     privacy        dl/media/extras
//!    ^        ^          ^           ^            ^
//!    +--------+----------+-----------+------------+
//!                        |
//!                    mirage-ui  ->  apps/mirage (desktop)  /  mobile/android (JNI)
//! ```

pub mod container;
pub mod download;
pub mod engine;
pub mod error;
pub mod extras;
pub mod ids;
pub mod media;
pub mod net;
pub mod privacy;
pub mod workspace;

pub use container::*;
pub use download::*;
pub use engine::*;
pub use error::*;
pub use extras::*;
pub use ids::*;
pub use media::*;
pub use net::*;
pub use privacy::*;
pub use workspace::*;

/// Crate version, surfaced in the About panel and `--version`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Product name used for config dirs, window titles and user agents.
pub const PRODUCT: &str = "Mirage";

/// Default user-agent template. `{version}` is substituted at runtime.
pub const DEFAULT_UA_TEMPLATE: &str =
    "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0 Mirage/{version}";
