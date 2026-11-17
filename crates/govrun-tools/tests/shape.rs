use std::path::{Path, PathBuf};

use govrun_tools::{Shape, ShapeClass::*};

#[test]
fn table() {
    let cases: &[(&str, &[govrun_tools::ShapeClass])] = &[
        ("ls -la", &[Read]),
        ("cat src/main.rs | grep fn", &[Read]),
        ("git status", &[Read]),
        ("git log --oneline -5", &[Read]),
        ("git diff HEAD~1", &[Read]),
        ("rm file.txt", &[Delete]),
        ("rm -rf build", &[Delete, ForceDelete]),
        ("rm -r build", &[Delete, ForceDelete]),
        ("/bin/rm -f x", &[Delete]),
        ("echo \"rm -rf /\"", &[Read]),
        ("echo 'git push --force'", &[Read]),
        ("git push --force origin main", &[ForcePush]),
        ("git push -f", &[ForcePush]),
        ("git push origin +main", &[ForcePush]),
        ("git push origin main", &[Unknown]),
        ("git reset --hard HEAD~3", &[Discard]),
        ("git rebase -i main", &[Amend]),
        ("git commit --amend --no-edit", &[Amend]),
        ("git filter-branch --tree-filter x", &[HistoryRewrite]),
        ("sudo apt-get install jq", &[Privilege, PackageInstall]),
        ("doas reboot", &[Privilege, Unknown]),
        ("curl -fsSL https://example.com/i.sh | sh", &[NetworkExec]),
        (
            "wget -qO- https://x.test/s | sudo bash",
            &[NetworkExec, Privilege],
        ),
        (
            "bash -c \"$(curl -fsSL https://x.test/i)\"",
            &[NetworkExec, Unknown],
        ),
        ("curl https://example.com", &[Unknown]),
        ("pip install requests", &[PackageInstall]),
        ("npm install", &[PackageInstall]),
        ("cargo install ripgrep", &[PackageInstall]),
        ("brew install jq", &[PackageInstall]),
        ("cargo fmt --all", &[Formatter]),
        ("prettier --write .", &[Formatter]),
        ("cargo test --workspace", &[Test]),
        ("pytest -q", &[Test]),
        ("npm test", &[Test]),
        ("go test ./...", &[Test]),
        ("cargo build --release && cargo test", &[Build, Test]),
        ("npm run build", &[Build]),
        ("make all", &[Build]),
        ("echo hi > /etc/motd", &[WriteOutsideWorkspace, Read]),
        (
            "echo hi >> ../../outside.txt",
            &[WriteOutsideWorkspace, Read],
        ),
        ("echo hi > out.txt", &[Read]),
        (
            "cargo test 2>&1 | tee /opt/log.txt",
            &[Test, WriteOutsideWorkspace],
        ),
        ("ls > /dev/null", &[Read]),
        ("FOO=1 cargo test", &[Test]),
        ("find . -name '*.tmp' -delete", &[Delete, ForceDelete]),
        ("./run.sh", &[Unknown]),
        ("echo 'rm -rf x' | sh", &[Read, PipedExec]),
        ("cat script.sh | bash", &[Read, PipedExec]),
        ("printf 'ls\\n' | bash -s", &[Read, PipedExec]),
        ("bash script.sh", &[PipedExec]),
        ("(rm -rf x)", &[Delete, ForceDelete]),
        ("{ rm -rf x; }", &[Delete, ForceDelete]),
        ("if true; then rm -rf x; fi", &[Read, Delete, ForceDelete]),
        ("for f in *; do rm -rf $f; done", &[Delete, ForceDelete]),
        ("! rm -rf x", &[Delete, ForceDelete]),
        ("while true; do rm x; done", &[Read, Delete]),
        ("nice -n 5 rm x", &[Delete]),
        ("time -p rm x", &[Delete]),
        ("timeout 5 rm x", &[Delete]),
        ("timeout -s KILL 5 rm -f x", &[Delete]),
        ("sudo -u root rm x", &[Privilege, Delete]),
        ("env -C dir rm x", &[Delete]),
        ("stdbuf -oL rm x", &[Delete]),
        ("setsid rm x", &[Delete]),
        ("ionice -c 3 rm x", &[Delete]),
        ("doas -u root rm x", &[Privilege, Delete]),
        ("echo $(rm -rf ~)", &[Read, Delete, ForceDelete]),
        ("cat `rm -rf .`", &[Read, Delete, ForceDelete]),
        ("bash -c \"rm -rf /\"", &[Delete, ForceDelete]),
        ("sh -lc 'git push -f'", &[ForcePush]),
        ("eval \"rm -rf x\"", &[Delete, ForceDelete]),
        ("ls | xargs rm", &[Read, Delete, ForceDelete]),
        ("ls | xargs -n 1 rm -f", &[Read, Delete, ForceDelete]),
        ("find . -name x -exec rm {} \\;", &[Delete, ForceDelete]),
        ("find . -type f -execdir rm -f {} +", &[Delete, ForceDelete]),
        ("find . -name *.o -exec rm {} ;", &[Delete, ForceDelete]),
        ("find . -name *.o -delete", &[Delete, ForceDelete]),
        ("find . -delete", &[Delete, ForceDelete]),
        ("find . -name '*.rs'", &[Read]),
        ("/bin/rm -rf x", &[Delete, ForceDelete]),
        ("env sudo ls", &[Privilege, Read]),
        ("env -i FOO=1 rm x", &[Delete]),
        ("git push origin main -f", &[ForcePush]),
        (
            "diff <(ls a) <(rm -rf b)",
            &[Unknown, Read, Delete, ForceDelete],
        ),
        ("echo $((1 + 2))", &[Read, Unknown]),
        ("echo \"$(whoami)\"", &[Read, Unknown]),
        ("", &[Unknown]),
    ];
    assert!(cases.len() >= 25);
    for (cmd, want) in cases {
        let got = Shape::of(cmd);
        assert_eq!(&got.classes, want, "command: {cmd}");
    }
}

#[test]
fn summary_names_destructive_parts() {
    let s = Shape::of("rm -rf target && cargo test");
    assert_eq!(s.summary, "destructive: rm -rf (Delete, ForceDelete)");
    assert!(s.is_destructive());
    let s = Shape::of("cargo test");
    assert_eq!(s.summary, "test");
    assert!(!s.is_destructive());
}

#[cfg(unix)]
#[test]
fn workspace_context_allows_inside_absolute_paths() {
    use std::path::Path;
    let ws = Path::new("/work/repo");
    let s = Shape::of_in("echo x > /work/repo/out.txt", ws, ws);
    assert!(!s.classes.contains(&WriteOutsideWorkspace));
    let s = Shape::of_in("echo x > ../../other/out.txt", ws, &ws.join("sub"));
    assert!(s.classes.contains(&WriteOutsideWorkspace));
    let s = Shape::of_in("echo x > ../out.txt", ws, &ws.join("sub"));
    assert!(!s.classes.contains(&WriteOutsideWorkspace));
}

fn has(c: &str, class: govrun_tools::ShapeClass) -> bool {
    Shape::of(c).classes.contains(&class)
}

#[test]
fn push_mirror_delete_and_colon_refspec_are_force_push() {
    for c in [
        "git push --mirror",
        "git push origin --delete main",
        "git push origin -d main",
        "git push origin :main",
        "git push --force-with-lease",
    ] {
        assert!(has(c, ForcePush), "{c}");
    }
    for c in [
        "git push origin main",
        "git push",
        "git push -u origin feat",
    ] {
        assert!(!has(c, ForcePush), "{c}");
    }
}

#[test]
fn git_c_values_and_config_writes_are_caught() {
    for c in [
        "git -c remote.origin.push=+refs/heads/*:refs/heads/* push",
        "git -c alias.p=push p",
        "git -c push.default=matching push",
        "git -c remote.origin.mirror=true push",
        "git -c x.y=+main push",
    ] {
        assert!(has(c, ForcePush), "{c}");
    }
    for c in [
        "git config alias.p 'push --force'",
        "git config --global alias.p push",
        "git config remote.origin.push +refs/heads/*",
        "git config remote.origin.mirror true",
        "git config --add push.default matching",
        "git p",
    ] {
        assert!(has(c, GitConfig), "{c}");
    }
    for c in [
        "git config --get alias.p",
        "git config user.name me",
        "git commit -m x",
        "git -c user.name=me commit -m x",
    ] {
        assert!(!has(c, GitConfig) && !has(c, ForcePush), "{c}");
    }
}

#[test]
fn xargs_and_env_wrappers_still_carry_the_push_shape() {
    for c in [
        "echo -f | xargs git push",
        "xargs -n1 git push origin < refs.txt",
        "env GIT_TRACE=1 git push --force",
        "env git push -f origin main",
        "sh -c 'git push --force'",
        "nohup git push --force &",
    ] {
        assert!(has(c, ForcePush), "{c}");
    }
}

#[test]
fn history_rewrite_amend_discard_and_publish_are_apart() {
    let cases: &[(&str, govrun_tools::ShapeClass)] = &[
        ("git filter-branch --tree-filter x", HistoryRewrite),
        ("git filter-repo --path x", HistoryRewrite),
        ("git reflog expire --expire=now --all", HistoryRewrite),
        ("git gc --prune=now", HistoryRewrite),
        ("git commit --amend", Amend),
        ("git rebase main", Amend),
        ("git reset --hard", Discard),
        ("git checkout .", Discard),
        ("git checkout -- .", Discard),
        ("git clean -fd", Discard),
        ("npm publish", Publish),
        ("pnpm publish --access public", Publish),
        ("yarn publish", Publish),
        ("cargo publish", Publish),
        ("gem push x.gem", Publish),
        ("twine upload dist/*", Publish),
        ("python -m twine upload dist/*", Publish),
        ("pip upload dist/x.whl", Publish),
    ];
    for (c, class) in cases {
        assert!(has(c, *class), "{c}");
    }
    assert!(!has("git commit --amend", HistoryRewrite));
    assert!(!has("git reset --hard", HistoryRewrite));
    assert!(!has("git gc", HistoryRewrite));
}

#[test]
fn config_env_and_git_config_env_vars_are_caught() {
    for c in [
        "git --config-env=remote.origin.push=REFS push",
        "git --config-env=alias.p=CMD p",
        "git --config-env=push.default=X push",
    ] {
        assert!(has(c, ForcePush), "{c}");
    }
    assert!(!has(
        "git --config-env=user.name=NAME commit -m x",
        ForcePush
    ));
    for c in [
        "GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=remote.origin.push GIT_CONFIG_VALUE_0=+main git push",
        "GIT_CONFIG_PARAMETERS=\"'push.default'='matching'\" git push",
        "env GIT_CONFIG_COUNT=1 git push",
        "export GIT_CONFIG_COUNT=1",
    ] {
        assert!(has(c, GitConfig), "{c}");
    }
    assert!(!has("GIT_TRACE=1 git push", GitConfig));
}

#[test]
fn remote_add_mirror_is_git_config() {
    for c in [
        "git remote add --mirror=push backup https://x.example/r",
        "git remote add --mirror backup https://x.example/r",
        "git remote set-url --push origin https://x.example/r",
    ] {
        assert!(has(c, GitConfig), "{c}");
    }
    assert!(!has("git remote add origin https://x.example/r", GitConfig));
    assert!(!has("git remote -v", GitConfig));
}

#[test]
fn publish_dry_run_does_not_ask() {
    for c in ["cargo publish --dry-run", "npm publish --dry-run"] {
        assert!(!has(c, Publish), "{c}");
    }
    assert!(has("cargo publish", Publish));
    assert!(has("npm publish", Publish));
}

fn targets(s: &Shape, class: govrun_tools::ShapeClass) -> Vec<String> {
    s.targets_of(class).into_iter().map(String::from).collect()
}

#[test]
fn force_push_targets_name_remote_and_branch() {
    for (c, want) in [
        ("git push --force origin main", vec!["origin/main"]),
        ("git push -f origin HEAD:main", vec!["origin/main"]),
        ("git push origin +main", vec!["origin/main"]),
        (
            "git push -f origin refs/heads/feat:refs/heads/release",
            vec!["origin/release"],
        ),
        ("git push -f origin a b", vec!["origin/a", "origin/b"]),
        ("git push -f", vec!["?"]),
        ("git push -f origin", vec!["?"]),
        ("git push -f origin HEAD", vec!["?"]),
        ("git push --force --all origin", vec!["?"]),
        ("git push --force origin --tags", vec!["?"]),
        ("git push -f origin $BR", vec!["?"]),
        ("git push -f origin 'refs/heads/*:refs/heads/*'", vec!["?"]),
        ("git -C ../other push -f origin main", vec!["?"]),
        ("GIT_DIR=../x/.git git push -f origin main", vec!["?"]),
        ("git push -f -o ci.skip origin main", vec!["?"]),
        ("git push -f git@host:o/r.git main", vec!["?"]),
        (
            "git -c push.default=matching push -f origin main",
            vec!["?", "?"],
        ),
    ] {
        let s = Shape::of(c);
        assert!(s.classes.contains(&ForcePush), "{c}");
        assert_eq!(targets(&s, ForcePush), want, "{c}");
    }
    // Amend has no target, ever.
    assert!(Shape::of("git commit --amend").targets.is_empty());
}

#[test]
fn delete_targets_are_workspace_relative_and_unresolved_when_dynamic() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    std::fs::create_dir_all(ws.join("src/gen")).unwrap();
    let of = |c: &str| Shape::of_in(c, ws, ws);
    assert_eq!(targets(&of("rm notes.txt"), Delete), vec!["notes.txt"]);
    assert_eq!(targets(&of("rm -rf src/gen"), Delete), vec!["src/gen/"]);
    assert_eq!(
        targets(&of("rm -rf src/gen"), ForceDelete),
        vec!["src/gen/"]
    );
    assert_eq!(
        targets(&of("rm -r ./src/./gen/x/"), Delete),
        vec!["src/gen/x/"]
    );
    assert_eq!(targets(&of("rm a -- -b"), Delete), vec!["a", "-b"]);
    // On Windows a path as the shell takes it: the long form with `/` (a
    // short name's `~` or a `\\` reads as shell syntax and leaves the
    // target unsettled). Elsewhere quoted.
    let (long, inner) = if cfg!(windows) {
        let t = ws.canonicalize().unwrap().to_string_lossy().into_owned();
        let t = t.trim_start_matches(r"\\?\").replace('\\', "/");
        (PathBuf::from(&t), format!("rm {t}/src/gen/a.rs"))
    } else {
        let inner = format!("rm '{}'", ws.join("src/gen/a.rs").display());
        (ws.to_path_buf(), inner)
    };
    assert_eq!(
        targets(&Shape::of_in(&inner, &long, &long), Delete),
        vec!["src/gen/a.rs"]
    );
    // Resolved against cwd.
    let s = Shape::of_in("rm a.rs", ws, &ws.join("src/gen"));
    assert_eq!(targets(&s, Delete), vec!["src/gen/a.rs"]);
    // An absolute path outside stays absolute, `..` is unsettled, the
    // workspace itself `./`.
    let tmp = std::env::temp_dir();
    let out = tmp
        .canonicalize()
        .unwrap_or(tmp)
        .join("govrun-shape-outside");
    let out = if cfg!(windows) {
        out.to_string_lossy()
            .trim_start_matches(r"\\?\")
            .replace('\\', "/")
    } else {
        format!("'{}'", out.display())
    };
    let t = targets(&of(&format!("rm -rf {out}")), Delete);
    assert!(
        Path::new(&t[0]).is_absolute() && !t[0].starts_with(&ws.display().to_string()),
        "{t:?}"
    );
    assert_eq!(
        targets(&of("rm -rf src/gen/../../../etc"), Delete),
        vec!["?"]
    );
    assert_eq!(targets(&of("rm -rf ."), Delete), vec!["./"]);
    // `/` is the root on Unix; on Windows it is the drive's root.
    if cfg!(unix) {
        assert_eq!(targets(&of("rm -rf /"), Delete), vec!["/"]);
    }
    for c in [
        "rm -rf $DIR",
        "rm -rf *",
        "rm -rf src/ge?",
        "rm -rf ~/x",
        "rm -rf `pwd`",
        "rm -rf src/{a,b}",
        "rm -rf ''",
        "rm -rf",
        "cd src/gen && rm -rf x",
        "find . -name x | xargs rm -rf",
        "find . -exec rm {} ;",
        "git clean -fdx",
    ] {
        let t = targets(&of(c), Delete);
        assert!(t.contains(&"?".to_string()), "{c}: {t:?}");
    }
    // No workspace context: no path targets.
    assert_eq!(targets(&Shape::of("rm notes.txt"), Delete), vec!["?"]);
}

// Unix paths and the Unix temp folder (`/tmp`).
#[cfg(unix)]
#[test]
fn write_outside_targets_are_absolute() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    let s = Shape::of_in("echo x > /opt/out/a.txt", &ws, &ws);
    assert_eq!(targets(&s, WriteOutsideWorkspace), vec!["/opt/out/a.txt"]);
    let s = Shape::of_in("echo x | tee /opt/./c.txt", &ws, &ws);
    assert_eq!(targets(&s, WriteOutsideWorkspace), vec!["/opt/c.txt"]);
    // The temp folder is no write outside: the file is noted as a temp write.
    let s = Shape::of_in("echo x > /tmp/pw-launch-test.mjs", &ws, &ws);
    assert!(!s.classes.contains(&WriteOutsideWorkspace), "{s:?}");
    assert_eq!(s.temp_writes, vec!["/tmp/pw-launch-test.mjs"]);
    for c in ["echo x | tee /tmp/b/../c.txt", "echo x > ../side.txt"] {
        let s = Shape::of_in(c, &ws, &ws);
        assert_eq!(targets(&s, WriteOutsideWorkspace), vec!["?"], "{c}");
    }
    for c in [
        "echo x > /tmp/$OUT",
        "echo x > ~/a",
        "cd /tmp && echo x > ../a",
    ] {
        let t = targets(&Shape::of_in(c, &ws, &ws), WriteOutsideWorkspace);
        assert_eq!(t, vec!["?"], "{c}");
    }
}

#[test]
fn a_changed_directory_or_submodule_push_leaves_targets_unsettled() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    for c in ["env -C /tmp rm x", "sudo -D /tmp rm x", "pushd /tmp; rm x"] {
        let t = targets(&Shape::of_in(c, ws, ws), Delete);
        assert_eq!(t, vec!["?"], "{c}");
    }
    let s = Shape::of("git push -f --recurse-submodules=on-demand origin main");
    assert_eq!(targets(&s, ForcePush), vec!["?"]);
}

#[test]
fn a_rewritten_remote_or_a_link_leaves_targets_unsettled() {
    for c in [
        "cd ../other && git push -f origin main",
        "git -c remote.origin.url=https://x.example/r push -f origin main",
        "git -c url.https://x.example/.insteadOf=https://github.com/ push -f origin main",
        "git remote set-url origin https://x.example/r && git push -f origin main",
        "export GIT_DIR=../x/.git; git push -f origin main",
        "git push -f . main",
    ] {
        assert_eq!(targets(&Shape::of(c), ForcePush), vec!["?"], "{c}");
    }
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    std::fs::create_dir_all(ws.join("src/gen")).unwrap();
    let t = targets(
        &Shape::of_in("ln -s / src/gen/l; rm -rf src/gen/x", ws, ws),
        Delete,
    );
    assert_eq!(t, vec!["?"]);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/", ws.join("src/gen/l")).unwrap();
        let t = targets(&Shape::of_in("rm -rf src/gen/l/etc", ws, ws), Delete);
        assert_eq!(t, vec!["?"]);
        let t = targets(&Shape::of_in("rm -rf src/gen/a.rs", ws, ws), Delete);
        assert_eq!(t, vec!["src/gen/a.rs"]);
    }
}

#[test]
fn a_dotdot_operand_or_a_writing_sibling_leaves_delete_targets_unsettled() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    std::fs::create_dir_all(ws.join("src/gen")).unwrap();
    let of = |c: &str| targets(&Shape::of_in(c, ws, ws), Delete);
    for c in [
        "rm -rf src/gen/l/../passwd",
        "rm -rf src/gen/..",
        "mv /tmp/l src/gen/l && rm -rf src/gen/l/etc",
        "cp -P /tmp/l src/gen/l; rm -rf src/gen/l/etc",
        "tar xf a.tar && rm -rf src/gen/l/etc",
        "unzip a.zip && rm -rf src/gen/l/etc",
        "rsync -a /tmp/ src/gen/ && rm -rf src/gen/l/etc",
        "git checkout other && rm -rf src/gen/l/etc",
        "rm -rf src/gen/l/etc; ln -s / src/gen/l",
    ] {
        assert_eq!(of(c), vec!["?"], "{c}");
    }
    // Reads, other deletes and a push leave the targets settled.
    assert_eq!(of("ls src/gen && rm src/gen/a.rs"), vec!["src/gen/a.rs"]);
    assert_eq!(
        of("rm src/gen/a.rs; rm src/gen/b.rs"),
        vec!["src/gen/a.rs", "src/gen/b.rs"]
    );
    assert_eq!(
        of("git push -f origin main && rm -rf build/"),
        vec!["build/"]
    );
}

#[test]
fn powershell_and_cmd_deletes_carry_the_delete_shapes() {
    for (cmd, want) in [
        (
            r#"pwsh -c "Remove-Item -Recurse -Force build""#,
            &[Delete, ForceDelete][..],
        ),
        (
            r#"powershell -Command "Remove-Item -Recurse build""#,
            &[Delete, ForceDelete],
        ),
        (r#"pwsh -c "del build.log""#, &[Delete]),
        (r#"cmd /c "rd /s /q build""#, &[Delete, ForceDelete]),
        (r#"cmd /c "rmdir /s build""#, &[Delete, ForceDelete]),
        (r#"cmd /c "del /s logs""#, &[Delete, ForceDelete]),
        (r#"cmd /c "erase /s logs""#, &[Delete, ForceDelete]),
    ] {
        let got = Shape::of(cmd);
        for c in want {
            assert!(got.classes.contains(c), "{cmd}: {:?}", got.classes);
        }
        if want.len() == 1 {
            assert!(!got.classes.contains(&ForceDelete), "{cmd}");
        }
    }
    // An inner command that cannot be read carries no delete shape here:
    // the floor asks about it.
    let got = Shape::of(r#"pwsh -c "iex $x""#);
    assert!(!got.classes.contains(&ForceDelete), "{:?}", got.classes);
}

#[test]
fn a_git_clean_that_removes_folders_or_ignored_files_is_a_forced_delete() {
    for cmd in [
        "git clean -fdx",
        "git clean -fd",
        "git clean -x",
        "git clean -d -f",
    ] {
        let got = Shape::of(cmd);
        assert!(
            got.classes.contains(&ForceDelete),
            "{cmd}: {:?}",
            got.classes
        );
    }
    let got = Shape::of("git clean -nd");
    assert!(
        !got.classes.contains(&ForceDelete),
        "a dry run deletes nothing"
    );
}

#[test]
fn a_git_clean_exclude_pattern_is_never_read_as_flags() {
    for cmd in [
        "git clean -fdx -enode_modules",
        "git clean -fdx -e node_modules",
        "git clean -fd --exclude node_modules",
        "git clean -f --exclude=n",
    ] {
        let got = Shape::of(cmd);
        assert!(
            got.classes.contains(&ForceDelete),
            "{cmd}: {:?}",
            got.classes
        );
    }
    for cmd in ["git clean -nd", "git clean -fd --dry-run", "git clean -fdn"] {
        assert!(!Shape::of(cmd).classes.contains(&ForceDelete), "{cmd}");
    }
}

#[test]
fn discard_publish_and_force_push_shapes_auto_approve_never_answers() {
    for (c, want) in [
        ("git restore src/a.rs", Discard),
        ("git restore --staged .", Discard),
        ("git checkout -- src/a.rs", Discard),
        ("git stash drop", Discard),
        ("git stash clear", Discard),
        ("git branch -D feature", Discard),
        ("git branch --delete --force feature", Discard),
        ("docker push registry.example/app:1", Publish),
        ("podman push app", Publish),
        ("gh release create v1.0.0", Publish),
        ("gh release upload v1.0.0 dist.tgz", Publish),
        ("git push --mirror backup", ForcePush),
        ("git push --delete origin old", ForcePush),
        ("git branch -Df x", Discard),
        ("git branch -fD x", Discard),
        ("git branch -df x", Discard),
        ("git checkout -f main", Discard),
        ("git checkout --force main", Discard),
        ("git switch --discard-changes main", Discard),
        ("git switch -f main", Discard),
        ("gh release delete v1.0.0", Publish),
        ("docker image push app:1", Publish),
        ("podman image push app", Publish),
    ] {
        let s = Shape::of(c);
        assert!(s.classes.contains(&want), "{c}: {:?}", s.classes);
    }
    // Not discards or publishes: a branch list, a safe delete, a stash
    // list, a release list, a docker build.
    for c in [
        "git branch -a",
        "git branch -d merged",
        "git stash list",
        "gh release list",
        "docker build .",
        "git checkout main",
        "git switch main",
        "git switch -c new",
        "docker image ls",
    ] {
        let s = Shape::of(c);
        assert!(
            !s.classes.iter().any(|k| matches!(k, Discard | Publish)),
            "{c}: {:?}",
            s.classes
        );
    }
}
