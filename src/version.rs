//! Build version and release coordinates.

/// The version shown by `--version`. Release builds set `HYPERWAVE_VERSION` from the git tag;
/// local builds get a `-dev` suffix so they never trigger update notices.
pub const VERSION: &str = match option_env!("HYPERWAVE_VERSION") {
    Some(v) => v,
    None => concat!(env!("CARGO_PKG_VERSION"), "-dev"),
};

/// GitHub repository that publishes releases and the installer scripts.
pub const REPO: &str = "jmelosegui/hyperwave";

pub fn is_dev_build() -> bool {
    VERSION.ends_with("-dev")
}
