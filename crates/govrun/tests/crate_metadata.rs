//! Every workspace crate names its authors, licence, repository and a
//! description of its own, so each published crate carries them.

use std::path::Path;

/// Crates another change still has to bring in line (their manifests are
/// being edited elsewhere); each must gain `authors.workspace = true` and a
/// description of its own.
const PENDING: &[&str] = &["govrun-native"];

fn workspace_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/govrun sits two levels below the root")
}

fn read(path: &Path) -> toml::Table {
    std::fs::read_to_string(path)
        .unwrap()
        .parse::<toml::Table>()
        .unwrap()
}

fn sub(t: &toml::Table, key: &str) -> toml::Table {
    t.get(key)
        .and_then(|v| v.as_table())
        .cloned()
        .unwrap_or_default()
}

#[test]
fn every_crate_has_authors_licence_repository_and_description() {
    let root = workspace_root();
    let shared = sub(
        &sub(&read(&root.join("Cargo.toml")), "workspace"),
        "package",
    );
    assert_eq!(
        shared["authors"].as_array().unwrap()[0].as_str(),
        Some("SecureVector")
    );
    assert_eq!(shared["license"].as_str(), Some("Apache-2.0"));
    assert_eq!(
        shared["repository"].as_str(),
        Some("https://github.com/Secure-Vector/GovRun")
    );
    let licence = std::fs::read_to_string(root.join("LICENSE")).unwrap();
    assert!(licence.contains("Apache License") && licence.contains("Version 2.0"));

    let mut crates: Vec<_> = std::fs::read_dir(root.join("crates"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("Cargo.toml").is_file())
        .collect();
    crates.sort();
    assert!(crates.len() >= 20, "{crates:?}");
    let mut missing = Vec::new();
    for dir in crates {
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        let pkg = sub(&read(&dir.join("Cargo.toml")), "package");
        let inherited = |k: &str| {
            pkg.get(k)
                .and_then(|v| v.get("workspace"))
                .and_then(|w| w.as_bool())
                == Some(true)
                && shared.contains_key(k)
        };
        for key in ["authors", "license", "repository"] {
            if !(inherited(key) || pkg.contains_key(key)) {
                missing.push(format!("{name}: {key}"));
            }
        }
        // The description is the crate's own line, not the shared one.
        match pkg.get("description").and_then(|d| d.as_str()) {
            Some(d) if !d.trim().is_empty() && !d.contains('\n') => {}
            _ => missing.push(format!("{name}: description")),
        }
    }
    // An exemption must not outlive its gap: each pending crate is still
    // missing something.
    for p in PENDING {
        assert!(
            missing.iter().any(|m| m.starts_with(&format!("{p}:"))),
            "{p} is complete now: remove it from PENDING"
        );
    }
    let unexpected: Vec<&String> = missing
        .iter()
        .filter(|m| !PENDING.iter().any(|p| m.starts_with(&format!("{p}:"))))
        .collect();
    assert!(unexpected.is_empty(), "missing fields: {unexpected:?}");
}

#[test]
fn notices_and_notice_file_exist() {
    let root = workspace_root();
    let notices = std::fs::read_to_string(root.join("THIRD-PARTY-NOTICES.md")).unwrap();
    assert!(notices.starts_with("# Third-party notices"));
    assert!(notices.contains("| serde |"));
    let notice = std::fs::read_to_string(root.join("NOTICE")).unwrap();
    assert!(notice.contains("GovRun by SecureVector"));
    assert!(notice.contains("TOON specification"));
    assert!(notice.contains("only to identify those products"));
}
