//! Whether a stdio server runs code from a session root (the workspace
//! or a folder added to the session): code the agent can edit. Such a
//! server is never restarted by itself; the user starts it again.
//!
//! Not [`govrun_core::ext::pinning`]: it marks every package runner
//! partial, while a runner whose package comes from the user's global
//! cache runs nothing from the workspace.

use std::path::{Path, PathBuf};

use govrun_core::ext::expand_home;

/// Whether `arg` is one of `flags`: exactly, as `--flag=value`, or (a
/// one-letter flag in `attached`) with its value attached (`-Ilib`).
fn is_flag(arg: &str, flags: &[&str], attached: bool) -> bool {
    flags.iter().any(|f| {
        arg == *f
            || (f.starts_with("--") && arg.starts_with(&format!("{f}=")))
            || (attached && f.len() == 2 && !arg.starts_with("--") && arg.starts_with(f))
    })
}

/// For an interpreter: `Some(true)` when it runs inline code, loads code
/// by name or a flag's path, or has no script file outside the roots
/// (`outside` says whether an argument names one); `Some(false)` for a
/// plain script outside them; `None` for another program.
fn interpreter_refuses(
    base: &str,
    args: &[String],
    outside: &dyn Fn(&str) -> bool,
) -> Option<bool> {
    let python = base == "python"
        || base
            .strip_prefix("python")
            .is_some_and(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit() || c == '.'));
    let any = |flags: &[&str], attached: bool| args.iter().any(|a| is_flag(a, flags, attached));
    let node_flags: &[&str] = &[
        "-e",
        "-p",
        "-r",
        "--eval",
        "--print",
        "--require",
        "--import",
        "--loader",
        "--experimental-loader",
        "--experimental-import",
    ];
    let loads = match base {
        _ if python => any(&["-c", "-m"], true),
        "node" | "nodejs" | "tsx" | "ts-node" => any(node_flags, false),
        "ruby" => any(&["-e", "-r", "-I"], true),
        "perl" => any(&["-e", "-E", "-M", "-m", "-I"], true),
        "php" => any(&["-r"], true),
        // `-c`, alone or in a cluster such as `-lc`.
        "sh" | "bash" | "zsh" => args
            .iter()
            .any(|a| !a.starts_with("--") && a.starts_with('-') && a.contains('c')),
        "pwsh" | "powershell" => args.iter().any(|a| {
            let a = a.to_ascii_lowercase();
            ["-c", "-command", "-e", "-ec", "-encodedcommand"].contains(&a.as_str())
        }),
        "deno" => args.first().is_none_or(|a| a != "run"),
        "bun" => false,
        _ => return None,
    };
    // `deno run x`, `bun run x`: the script follows the subcommand.
    let rest = match (base, args.first().map(String::as_str)) {
        ("deno" | "bun", Some("run")) => &args[1..],
        _ => args,
    };
    let script = rest.iter().find(|a| !a.starts_with('-'));
    Some(loads || !script.is_some_and(|a| outside(a)))
}

/// The package a node runner runs (`npx -y @scope/pkg@1`), its version
/// cut off; `None` for a runner that is not one.
fn node_package(base: &str, args: &[String]) -> Option<String> {
    let rest = match base {
        "npx" | "bunx" | "pnpx" => args,
        "npm" if args.first().is_some_and(|a| a == "exec" || a == "x") => &args[1..],
        "pnpm" | "yarn" if args.first().is_some_and(|a| a == "dlx") => &args[1..],
        "bun" if args.first().is_some_and(|a| a == "x") => &args[1..],
        _ => return None,
    };
    let mut named = None;
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        if let Some(v) = a.strip_prefix("--package=") {
            named = Some(v.to_string());
            break;
        }
        if a == "-p" || a == "--package" {
            named = it.next().cloned();
            break;
        }
        if !a.starts_with('-') {
            named = Some(a.clone());
            break;
        }
    }
    let spec = named?;
    // `@scope/name@1.2`, `name@latest`.
    let cut = spec
        .char_indices()
        .skip(1)
        .find(|(_, c)| *c == '@')
        .map_or(spec.len(), |(i, _)| i);
    Some(spec[..cut].to_string())
}

/// A python package runner (`uvx`, `uv tool run`, `pipx run`).
fn python_runner(base: &str, args: &[String]) -> bool {
    let first = args.first().map(String::as_str);
    base == "uvx"
        || (base == "uv" && first == Some("tool") && args.get(1).is_some_and(|a| a == "run"))
        || (base == "pipx" && first == Some("run"))
}

/// A package manager or build tool: it runs what a manifest in its
/// folder says.
fn reads_a_manifest(base: &str, args: &[String]) -> bool {
    const TOOLS: &[&str] = &[
        "npm",
        "yarn",
        "pnpm",
        "make",
        "just",
        "cargo",
        "go",
        "poetry",
        "pipenv",
        "hatch",
        "pdm",
        "rye",
        "uv",
        "gradle",
        "gradlew",
        "mvn",
        "rake",
        "bundle",
        "composer",
        "dotnet",
        "task",
        "nx",
        "turbo",
        "docker-compose",
    ];
    TOOLS.contains(&base) || (base == "docker" && args.first().is_some_and(|a| a == "compose"))
}

/// True when `argv`, started in `cwd`, runs code from inside one of
/// `roots` (canonical or not): its program or the `PATH` entry it is
/// found through, a file or folder an argument (or a `--flag=value`)
/// names, an interpreter loading a module by name in a root, or a
/// package runner whose package resolves from a root.
pub fn runs_workspace_code(argv: &[String], cwd: &Path, roots: &[PathBuf]) -> bool {
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let roots: Vec<PathBuf> = roots.iter().map(|r| canon(r)).collect();
    let inside = |p: &Path| {
        let c = canon(p);
        roots.iter().any(|r| c.starts_with(r))
    };
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let resolve = |a: &str| {
        let p = PathBuf::from(expand_home(a, home.as_deref()));
        if p.is_absolute() { p } else { cwd.join(p) }
    };
    let Some((program, args)) = argv.split_first() else {
        return false;
    };
    // a. The program, found as the spawn finds it.
    let named = PathBuf::from(expand_home(program, home.as_deref()));
    if named.is_absolute() || named.components().count() > 1 {
        if inside(&resolve(program)) {
            return true;
        }
    } else if let Some(path) = std::env::var_os("PATH") {
        let names: Vec<String> = if cfg!(windows) {
            ["", ".exe", ".cmd", ".bat"]
                .iter()
                .map(|x| format!("{program}{x}"))
                .collect()
        } else {
            vec![program.clone()]
        };
        'found: for dir in std::env::split_paths(&path) {
            let dir = if dir.is_relative() {
                cwd.join(dir)
            } else {
                dir
            };
            for n in &names {
                let p = dir.join(n);
                if p.is_file() {
                    if inside(&p) || inside(&dir) {
                        return true;
                    }
                    break 'found;
                }
            }
        }
    }
    // b. A file or folder an argument names.
    for a in args {
        let value = a
            .strip_prefix('-')
            .and_then(|f| f.split_once('='))
            .map(|(_, v)| v);
        for v in std::iter::once(a.as_str()).chain(value) {
            if !v.is_empty() {
                let p = resolve(v);
                if p.exists() && inside(&p) {
                    return true;
                }
            }
        }
    }
    let base = named
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let base = [".exe", ".cmd", ".bat"]
        .iter()
        .find_map(|x| base.strip_suffix(x))
        .unwrap_or(&base)
        .to_string();
    let in_root = inside(cwd);
    // d. A package runner: refused only when its package resolves
    // locally (else it comes from the user's cache).
    if let Some(pkg) = node_package(&base, args) {
        let bin = pkg.rsplit('/').next().unwrap_or(&pkg).to_string();
        for dir in cwd.ancestors() {
            for hit in [
                dir.join("node_modules").join(&pkg),
                dir.join("node_modules/.bin").join(&bin),
            ] {
                if hit.exists() && inside(&hit) {
                    return true;
                }
            }
        }
        return false;
    }
    if python_runner(&base, args) {
        return in_root
            && [".venv", "pyproject.toml", "uv.lock"]
                .iter()
                .any(|m| cwd.join(m).exists());
    }
    if !in_root {
        return false;
    }
    // c. An interpreter with inline or loaded code, or no script file
    // outside the roots.
    let outside = |a: &str| {
        let p = resolve(a);
        p.is_file() && !inside(&p)
    };
    if let Some(refuse) = interpreter_refuses(&base, args, &outside) {
        return refuse;
    }
    // A package manager or build tool reading a manifest here.
    reads_a_manifest(&base, args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn runners_and_interpreters_are_read_as_the_brief_says() {
        let ws = tempfile::tempdir().unwrap();
        let w = ws.path();
        let roots = vec![w.to_path_buf()];
        let away = tempfile::tempdir().unwrap();
        let script = away.path().join("srv.js");
        std::fs::write(&script, "").unwrap();
        let s = script.display().to_string();
        // Outside the workspace: fine.
        assert!(!runs_workspace_code(&v(&["node", &s]), w, &roots));
        assert!(!runs_workspace_code(
            &v(&["npx", "-y", "@a/b@1"]),
            w,
            &roots
        ));
        assert!(!runs_workspace_code(&v(&["uvx", "tool"]), w, &roots));
        // `deno run npm:x` has no script file outside the roots: refused.
        assert!(runs_workspace_code(
            &v(&["deno", "run", "npm:x"]),
            w,
            &roots
        ));
        assert!(runs_workspace_code(
            &v(&["deno", "run", "main.ts"]),
            w,
            &roots
        ));
        assert!(runs_workspace_code(
            &v(&["node", "--import", "tsx", &s]),
            w,
            &roots
        ));
        assert!(runs_workspace_code(
            &v(&["ruby", "-rbundler", &s]),
            w,
            &roots
        ));
        assert!(runs_workspace_code(
            &v(&["uv", "run", "--directory", "."]),
            w,
            &roots
        ));
        std::fs::write(w.join("pyproject.toml"), "").unwrap();
        assert!(runs_workspace_code(&v(&["uvx", "tool"]), w, &roots));
        // A scoped package's bin in a parent's node_modules.
        let sub = w.join("app");
        std::fs::create_dir_all(w.join("node_modules/.bin")).unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(w.join("node_modules/.bin/b"), "").unwrap();
        assert!(runs_workspace_code(
            &v(&["pnpm", "dlx", "@a/b"]),
            &sub,
            &roots
        ));
        // A program by path in the workspace.
        std::fs::create_dir_all(w.join("bin")).unwrap();
        std::fs::write(w.join("bin/srv"), "").unwrap();
        assert!(runs_workspace_code(&v(&["./bin/srv"]), w, &roots));
    }

    #[test]
    fn inline_code_scriptless_interpreters_and_manifest_tools_are_refused() {
        let ws = tempfile::tempdir().unwrap();
        let w = ws.path();
        std::fs::create_dir_all(w.join("sub")).unwrap();
        let roots = vec![w.to_path_buf()];
        let away = tempfile::tempdir().unwrap();
        let script = away.path().join("server.js");
        std::fs::write(&script, "").unwrap();
        let bin = away.path().join("srv");
        std::fs::write(&bin, "").unwrap();
        let (s, b) = (script.display().to_string(), bin.display().to_string());
        let refused = [
            v(&["python3", "-c", "import x"]),
            v(&["node", "-e", "require('x')"]),
            v(&["node", "--experimental-loader", "x", "app"]),
            v(&["ruby", "-I", "lib", "-e", "x"]),
            v(&["npm", "start"]),
            v(&["npm", "run", "serve"]),
            v(&["yarn", "dev"]),
            v(&["pnpm", "start"]),
            v(&["bun", "run", "x"]),
            v(&["make", "serve"]),
            v(&["cargo", "run"]),
            v(&["poetry", "run", "srv"]),
            v(&["npm", "--prefix", "sub", "start"]),
            v(&["node"]),
            v(&["docker", "compose", "up"]),
            v(&["uv", "run", "srv"]),
        ]
        .into_iter()
        .filter(|a| !runs_workspace_code(a, w, &roots))
        .collect::<Vec<_>>();
        let restarted = [
            v(&["npx", "somepkg"]),
            v(&["npm", "exec", "somepkg"]),
            v(&["uvx", "somepkg"]),
            v(&["uv", "tool", "run", "somepkg"]),
            v(&["node", &s]),
            v(&[&b]),
        ]
        .into_iter()
        .filter(|a| runs_workspace_code(a, w, &roots))
        .collect::<Vec<_>>();
        assert!(
            refused.is_empty() && restarted.is_empty(),
            "restarted but should not: {refused:?}; refused but should not: {restarted:?}"
        );
    }
}
