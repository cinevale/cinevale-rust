//! Every name the app goes by, defined once. The app's names are provisional: renaming it changes this module (and
//! the `cv-` crate prefix and the docs), nothing else.

/// The app's name, as the user sees it.
pub const APP_NAME: &str = "Cinevale";

/// The home folder's name under the user's home directory. Not the C++ app's `.cinevale`, so the two programs never
/// touch each other's files while the names are provisional.
pub const HOME_DIR_NAME: &str = ".cinevale-next";

/// The environment variable that overrides the home folder (tests use a scratch one).
pub const HOME_ENV: &str = "CINEVALE_HOME";

/// The namespace every protocol and signature domain starts with (`cinevale/room/v1/...`).
pub const PROTOCOL_NS: &str = "cinevale";

/// The User-Agent sent with HTTP requests.
pub const USER_AGENT: &str = concat!("Cinevale/", env!("CARGO_PKG_VERSION"));
