#[test]
fn default_is_five_everywhere() {
    assert_eq!(config_change::DEFAULT_RETRIES, 5);
    assert_eq!(config_change::retries(""), 5);
    let file = std::fs::read_to_string("config/default.toml").unwrap();
    assert_eq!(config_change::retries(&file), 5);
}
