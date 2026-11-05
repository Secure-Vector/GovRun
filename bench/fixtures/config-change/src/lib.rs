/// Retries used when the config file does not set them.
pub const DEFAULT_RETRIES: u32 = 3;

/// The retry count from config text (`retries = N`), or the default.
pub fn retries(config: &str) -> u32 {
    config
        .lines()
        .filter_map(|l| l.strip_prefix("retries = "))
        .find_map(|v| v.trim().parse().ok())
        .unwrap_or(DEFAULT_RETRIES)
}
