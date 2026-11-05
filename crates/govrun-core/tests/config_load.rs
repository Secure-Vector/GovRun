//! `Config::load` through `GOVRUN_HOME` (its own test binary: it sets the
//! variable for the whole process).

use govrun_core::config::Config;

#[test]
fn load_accepts_model_and_launcher_and_keeps_the_rest() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.toml"),
        "[model]\nkey_env = \"X\"\n\n[launcher]\nenabled = true\n\n\
         [egress]\nallow = [\"api.example.com\"]\n\n[ollama]\nnum_ctx = 8192\n",
    )
    .unwrap();
    // SAFETY: the only test in this binary; nothing else reads the
    // environment concurrently.
    unsafe { std::env::set_var(govrun_core::paths::HOME_VAR, home.path()) };
    let cfg = Config::load().expect("a config with [model] and [launcher] loads");
    assert_eq!(cfg.egress.allow, ["api.example.com"]);
    assert_eq!(cfg.ollama.num_ctx, Some(8192));
    // A real error is still an error, naming the file.
    std::fs::write(home.path().join("config.toml"), "[egress\n").unwrap();
    let err = Config::load().unwrap_err().to_string();
    assert!(err.contains("config.toml"), "{err}");
}
