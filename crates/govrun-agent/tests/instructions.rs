//! Project instruction files read beside the brief.

mod common;

use common::*;
use govrun_core::EventKind;
use tokio_util::sync::CancellationToken;

fn go() -> CancellationToken {
    CancellationToken::new()
}

fn system_text(rig: &Rig, n: usize) -> String {
    rig.provider.requests()[n]
        .system
        .iter()
        .map(|b| b.text.clone())
        .collect::<Vec<_>>()
        .join("\n")
}

fn guide_sources(rig: &Rig) -> Vec<String> {
    rig.audit
        .kinds()
        .into_iter()
        .filter_map(|k| match k {
            EventKind::GuideApplied { source, .. } => Some(source),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn root_and_nested_files_are_pinned_and_audited() {
    let rig = Rig::new(vec![Ok(text("ok"))]);
    rig.file("AGENTS.md", "Always run the unit tests.\n");
    std::fs::create_dir_all(rig.ws.join("pkg/sub")).unwrap();
    rig.file("pkg/CLAUDE.md", "Package rule: no unwrap.\n");
    let cwd = rig.ws.join("pkg/sub");
    let mut agent = rig.agent(Setup {
        cfg: Box::new(move |c| c.instructions_cwd = Some(cwd.clone())),
        ..Setup::default()
    });
    agent.run_turn("hi", go()).await.unwrap();
    let sys = system_text(&rig, 0);
    assert!(sys.contains("Always run the unit tests."), "{sys}");
    assert!(sys.contains("Package rule: no unwrap."), "{sys}");
    let sources = guide_sources(&rig);
    assert!(sources.contains(&"instructions:AGENTS.md".to_string()));
    assert!(sources.contains(&"instructions:pkg/CLAUDE.md".to_string()));
}

#[tokio::test]
async fn an_empty_also_list_reads_nothing() {
    let rig = Rig::new(vec![Ok(text("ok"))]);
    rig.file("AGENTS.md", "Never shown.\n");
    let mut agent = rig.agent(Setup {
        cfg: Box::new(|c| c.instructions.clear()),
        ..Setup::default()
    });
    agent.run_turn("hi", go()).await.unwrap();
    assert!(!system_text(&rig, 0).contains("Never shown."));
    assert!(
        !guide_sources(&rig)
            .iter()
            .any(|s| s.starts_with("instructions:"))
    );
}

#[tokio::test]
async fn the_cap_is_shared_with_the_brief() {
    let rig = Rig::new(vec![Ok(text("ok"))]);
    std::fs::create_dir_all(rig.ws.join(".govrun")).unwrap();
    // A brief that takes most of the cap leaves little for the file.
    let rules: String = (0..900).map(|i| format!("- rule {i}\n")).collect();
    rig.file(".govrun/brief.md", &format!("# Brief\n## Rules\n{rules}"));
    rig.file("AGENTS.md", &"word ".repeat(4_000));
    let mut agent = rig.agent(Setup::default());
    agent.run_turn("hi", go()).await.unwrap();
    let tokens: u32 = rig
        .audit
        .kinds()
        .into_iter()
        .filter_map(|k| match k {
            EventKind::GuideApplied { source, tokens }
                if source == "brief" || source.starts_with("instructions:") =>
            {
                Some(tokens)
            }
            _ => None,
        })
        .sum();
    assert!(tokens <= 4_000, "{tokens}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_file_outside_the_workspace_is_never_read() {
    let rig = Rig::new(vec![Ok(text("ok"))]);
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("AGENTS.md"), "Outside secret rule.\n").unwrap();
    std::os::unix::fs::symlink(outside.path().join("AGENTS.md"), rig.ws.join("AGENTS.md")).unwrap();
    let cwd = outside.path().to_path_buf();
    let mut agent = rig.agent(Setup {
        cfg: Box::new(move |c| c.instructions_cwd = Some(cwd.clone())),
        ..Setup::default()
    });
    agent.run_turn("hi", go()).await.unwrap();
    assert!(!system_text(&rig, 0).contains("Outside secret rule."));
}
