# Contributing to GovRun

Thank you for helping. This file says how to build and test the project, what a change must include, and the rules every contribution follows.

## Build and test

GovRun is a Rust workspace. The repository pins the toolchain in `rust-toolchain.toml`, and CI uses the same version. The `rust-version` in `Cargo.toml` is a separate promise: the oldest compiler that builds the crates. Do not raise it.

Run these before you open a pull request:

```
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked --no-fail-fast
```

Code that is compiled only on Windows needs the Windows clippy check too, because a plain `cargo check` misses some of the lints CI runs:

```
cargo clippy --workspace --all-targets --locked --target x86_64-pc-windows-msvc -- -D warnings
```

The Amazon Bedrock provider is behind the cargo feature `bedrock` (off by default), so the commands above do not compile it or its tests (the Bedrock egress pin among them). A change to `govrun-provider` or `govrun-native` also runs, on macOS or Linux:

```
cargo test -p govrun-provider -p govrun-native --locked --features bedrock
cargo clippy -p govrun-provider -p govrun-native --all-targets --locked --features bedrock -- -D warnings
```

Windows is excluded for this feature: its TLS crate (`ring`) needs the MSVC C headers, so it neither cross-checks from macOS or Linux nor ships on Windows yet.

The helper scripts have their own tests, and the repository has a hygiene check for what is published:

```
python3 -m unittest discover -s scripts -p 'test_*.py'
python3 scripts/export_public.py --check
```

The export check reads committed content, so commit first, then run it.

`prices/prices.json` is the price file `govrun prices check` reads. It is generated from the catalog, never edited by hand: after a price change in `crates/govrun-provider/assets/catalog.toml`, run `python3 scripts/prices_export.py` and commit both files (`--check` fails when the file is out of date).

## The eval suite

The evals drive a release build of the `govrun` binary in a pseudo-terminal against a fake model provider on the loopback interface. They need no real model and make no calls to a real provider.

```
cargo build -p govrun --locked --release
python3 evals/run.py --suite all
```

They need Python 3.11 or newer with `pyte` and `Pillow`. See `evals/README.md` for the options. Run the evals on their own, not at the same time as `cargo test`.

## Rules for a change

- **Tests first.** Write the test that fails, then the change that makes it pass. A bug fix includes a test that fails without the fix.
- **Additive edits.** Keep a change small and on topic. Do not reformat or reorder code you are not changing.
- **No new dependencies without a note.** If a change adds a dependency, say why in the pull request description.
- **Every dependency goes through `scripts/third_party_notices.py`.** After a dependency change, run `python3 scripts/third_party_notices.py` to rewrite `THIRD-PARTY-NOTICES.md`, and commit the result. CI runs the script with `--check` and `--flag`; a licence outside the allowed set fails the build.
- **Do not raise `rust-version`.**
- **Licence headers are not required** in source files. The project is under the Apache License 2.0, and your contribution is under it too.
- **Keys stay out of files and command lines.** Tests run on the loopback interface and never call a real provider.

## Clean-room rule

GovRun is written from scratch. Do not copy code, text, names or interface copy from any other coding harness or product into this repository. You may look at how other tools behave as a reference for what users expect, but what you write must be your own. A pull request that contains copied material will be closed.

## Commit messages

Write plain sentences that say what changed and why. Do not add lines that name the tool you used to write the change.

## Releasing

The npm package is not published by the tag on its own: the Release workflow creates the GitHub Release with `GITHUB_TOKEN`, and events made with that token start no other workflow.

1. Push the tag `v<version>` (the version in `Cargo.toml` and `npm/package.json`).
2. Approve the `release` environment when the Release workflow waits for it, then wait for it to attach the six archives and `SHA256SUMS` to a draft and publish it. Releases are immutable: a published release's files and tag cannot be changed, so a mistake means a new version, not an edit.
3. Run "Publish npm package" by hand (Actions, Run workflow), on the tag `v<version>`.
4. Approve the `production-npm` environment when the run waits for it.

A tag with a suffix, such as `v0.1.0-rc.1`, builds the same archives as a pre-release that never becomes the latest release. It is for checking the release build; the npm package is not published from it, since its version is not the one in `npm/package.json`.

## Reporting a security problem

Do not use a public issue. Follow `SECURITY.md`.
