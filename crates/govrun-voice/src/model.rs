//! OpenAI's Whisper base.en model file: where it lives, how it gets
//! there, and how it is checked. The file is pinned by its SHA-256 and
//! size; a file that does not match is never kept. Nothing downloads
//! without the user's explicit yes (the callers ask first).

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

/// How the model is named everywhere: it is OpenAI's, not GovRun's.
pub const MODEL_NAME: &str = "OpenAI Whisper base.en";
/// The model file in the models folder.
pub const MODEL_FILE: &str = "whisper-base-en.bin";
/// OpenAI's license, written beside the model.
pub const LICENSE_FILE: &str = "whisper-base-en.LICENSE";
/// OpenAI's MIT license for the Whisper code and weights.
pub const LICENSE_TEXT: &str = include_str!("../assets/WHISPER-LICENSE");
/// Where the file is published: an OCI artifact on the GitHub registry.
pub const SOURCE: &str = "ghcr.io/secure-vector/whisper-base-en";
/// The artifact's repository on the registry.
pub const REPOSITORY: &str = "secure-vector/whisper-base-en";
/// The registry.
pub const REGISTRY: &str = "https://ghcr.io";
/// Points the download at another registry (a test server on this
/// machine). For tests and evals only; the pinned digest stays.
pub const REGISTRY_ENV: &str = "GOVRUN_VOICE_REGISTRY";
/// OpenAI's specification: the model table and the requirements.
pub const SPEC_URL: &str = "https://github.com/openai/whisper";
/// OpenAI's model card.
pub const MODEL_CARD_URL: &str = "https://github.com/openai/whisper/blob/main/model-card.md";

/// A file's expected SHA-256 (lowercase hex) and size in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pin {
    pub sha256: &'static str,
    pub size: u64,
}

/// The one file voice accepts: OpenAI's base.en weights in whisper.cpp's
/// format, converted from OpenAI's official checkpoint.
pub const PIN: Pin = Pin {
    sha256: "1c9731bc1cf2b64e0f6c27a507576991d494969cb5954a042e1183547850ca02",
    size: 147_964_194,
};

/// The first line before the download ask, then [`facts`].
pub const INTRO: &str = "Voice uses OpenAI's Whisper base.en model, run on this machine.";

/// What the user is told before the download ask and by `govrun voice
/// status`: the size, where from, what it needs, and OpenAI's specs.
pub fn facts() -> Vec<String> {
    vec![
        format!("one-time download: 148 MB, from {SOURCE}"),
        "needs about 400 MB of free memory while transcribing, English only".to_string(),
        "MIT license, Copyright (c) 2022 OpenAI".to_string(),
        format!("specs: {}", SPEC_URL.trim_start_matches("https://")),
    ]
}

/// The download ask's line.
pub fn ask_line(dir: &Path) -> String {
    format!("Download to {}? y/n", dir.join(MODEL_FILE).display())
}

/// `<data dir>/models`.
pub fn models_dir() -> Option<PathBuf> {
    govrun_core::paths::data_dir().map(|d| d.join("models"))
}

/// The model file in `dir`.
pub fn model_path(dir: &Path) -> PathBuf {
    dir.join(MODEL_FILE)
}

/// The model is in `dir` with the pinned size (a quick check; the hash
/// is checked when it is installed and by [`verify`]).
pub fn installed(dir: &Path) -> bool {
    installed_as(dir, &PIN)
}

fn installed_as(dir: &Path, pin: &Pin) -> bool {
    std::fs::symlink_metadata(model_path(dir)).is_ok_and(|m| m.is_file() && m.len() == pin.size)
}

/// Streams `r` into SHA-256, at most `limit` bytes. `(hex, bytes read)`.
fn hash_reader<R: Read>(mut r: R, limit: u64) -> std::io::Result<(String, u64)> {
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut n = 0u64;
    loop {
        let got = r.read(&mut buf)?;
        if got == 0 {
            break;
        }
        n += got as u64;
        if n > limit {
            break;
        }
        h.update(&buf[..got]);
    }
    Ok((hex(&h.finalize()), n))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Checks the file at `path` against `pin`: size first, then the hash.
pub fn verify_file(path: &Path, pin: &Pin) -> Result<(), String> {
    let m = std::fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !m.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if m.len() != pin.size {
        return Err(format!(
            "{} is {} bytes, the model is {}",
            path.display(),
            m.len(),
            pin.size
        ));
    }
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let (sum, _) = hash_reader(f, pin.size).map_err(|e| format!("{}: {e}", path.display()))?;
    if sum != pin.sha256 {
        return Err(format!(
            "{} does not match the pinned SHA-256 (got {sum})",
            path.display()
        ));
    }
    Ok(())
}

/// [`verify_file`] for the installed model in `dir`.
pub fn verify(dir: &Path) -> Result<(), String> {
    verify_file(&model_path(dir), &PIN)
}

/// A temporary file beside the model, removed unless [`Part::keep`]
/// renames it into place.
struct Part {
    path: PathBuf,
    file: Option<std::fs::File>,
}

impl Part {
    fn create(dir: &Path) -> Result<Part, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = dir.join(format!(".{MODEL_FILE}.part-{}", std::process::id()));
        // A leftover of this name goes (a link itself, never its target);
        // the new file is created, never opened through a planted link.
        let _ = std::fs::remove_file(&path);
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Part {
            path,
            file: Some(file),
        })
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        match self.file.as_mut() {
            Some(f) => f
                .write_all(bytes)
                .map_err(|e| format!("{}: {e}", self.path.display())),
            None => Err("the download file is closed".to_string()),
        }
    }

    /// Flushed, the license written, then renamed to the model's name in
    /// `dir` (a model is never there without its license).
    fn keep(mut self, dir: &Path) -> Result<PathBuf, String> {
        if let Some(f) = self.file.take() {
            f.sync_all()
                .map_err(|e| format!("{}: {e}", self.path.display()))?;
        }
        write_license(dir)?;
        let dest = model_path(dir);
        std::fs::rename(&self.path, &dest).map_err(|e| format!("{}: {e}", dest.display()))?;
        Ok(dest)
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        self.file.take();
        let _ = std::fs::remove_file(&self.path);
    }
}

fn write_license(dir: &Path) -> Result<(), String> {
    let p = dir.join(LICENSE_FILE);
    govrun_core::fsutil::write_atomic(&p, LICENSE_TEXT).map_err(|e| format!("{}: {e}", p.display()))
}

/// Copies the model from `src` into `dir` (`govrun voice install --from`):
/// hashed while copied, kept only when it matches the pin.
pub fn install_from(src: &Path, dir: &Path) -> Result<PathBuf, String> {
    install_from_as(src, dir, &PIN)
}

fn install_from_as(src: &Path, dir: &Path, pin: &Pin) -> Result<PathBuf, String> {
    let m = std::fs::metadata(src).map_err(|e| format!("{}: {e}", src.display()))?;
    if !m.is_file() {
        return Err(format!("{} is not a regular file", src.display()));
    }
    if m.len() != pin.size {
        return Err(format!(
            "{} is {} bytes, the model is {}: not the {MODEL_NAME} file",
            src.display(),
            m.len(),
            pin.size
        ));
    }
    let mut f = std::fs::File::open(src).map_err(|e| format!("{}: {e}", src.display()))?;
    let mut part = Part::create(dir)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut n = 0u64;
    loop {
        let got = f
            .read(&mut buf)
            .map_err(|e| format!("{}: {e}", src.display()))?;
        if got == 0 {
            break;
        }
        n += got as u64;
        if n > pin.size {
            return Err(format!("{} grew while it was copied", src.display()));
        }
        h.update(&buf[..got]);
        part.write(&buf[..got])?;
    }
    check(&hex(&h.finalize()), n, pin)?;
    part.keep(dir)
}

fn check(sum: &str, n: u64, pin: &Pin) -> Result<(), String> {
    if n != pin.size {
        return Err(format!("got {n} bytes, the model is {}", pin.size));
    }
    if sum != pin.sha256 {
        return Err(format!(
            "the file does not match the pinned SHA-256 (got {sum}): nothing was kept"
        ));
    }
    Ok(())
}

/// Removes the model and its license from `dir`. True when a model was
/// there.
pub fn remove(dir: &Path) -> Result<bool, String> {
    let p = model_path(dir);
    let was = std::fs::symlink_metadata(&p).is_ok();
    for f in [p, dir.join(LICENSE_FILE)] {
        match std::fs::remove_file(&f) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", f.display())),
        }
    }
    Ok(was)
}

/// The registry to pull from: [`REGISTRY`], or [`REGISTRY_ENV`]'s value
/// when it is https, or http to this machine only.
pub fn registry(env: Option<&str>) -> Result<String, String> {
    let Some(v) = env.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(REGISTRY.to_string());
    };
    let u = reqwest::Url::parse(v).map_err(|e| format!("{REGISTRY_ENV}: {e}"))?;
    match u.scheme() {
        "https" => {}
        "http" if loopback(&u) => {}
        _ => {
            return Err(format!(
                "{REGISTRY_ENV}: https only (http only to this machine)"
            ));
        }
    }
    Ok(v.trim_end_matches('/').to_string())
}

fn loopback(u: &reqwest::Url) -> bool {
    let Some(h) = u.host_str() else {
        return false;
    };
    let h = h.trim_start_matches('[').trim_end_matches(']');
    h.eq_ignore_ascii_case("localhost")
        || h.parse::<std::net::IpAddr>().is_ok_and(|a| a.is_loopback())
}

/// Downloads the model into `dir` from `registry` (see [`registry`]):
/// an anonymous pull token, then the blob named by the pinned digest,
/// redirects followed to https hosts only. Hashed while it streams to a
/// temporary file, cut off past the pinned size, renamed into place only
/// when it matches. `progress(done, total)` after every chunk.
pub async fn download(
    dir: &Path,
    registry: &str,
    progress: impl FnMut(u64, u64),
) -> Result<PathBuf, String> {
    download_as(dir, registry, &PIN, progress).await
}

async fn download_as(
    dir: &Path,
    registry: &str,
    pin: &Pin,
    mut progress: impl FnMut(u64, u64),
) -> Result<PathBuf, String> {
    let local = reqwest::Url::parse(registry).is_ok_and(|u| loopback(&u));
    let policy = reqwest::redirect::Policy::custom(move |a| {
        let ok = a.url().scheme() == "https" || (local && loopback(a.url()));
        if a.previous().len() >= 10 || !ok {
            a.stop()
        } else {
            a.follow()
        }
    });
    let client = reqwest::Client::builder()
        .redirect(policy)
        .connect_timeout(Duration::from_secs(20))
        // A stalled transfer fails instead of hanging.
        .read_timeout(Duration::from_secs(60))
        .user_agent(concat!("govrun/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())?;
    let fail = |what: &str, e: reqwest::Error| format!("{what}: {}", one_line(&e.to_string()));
    let token_url = format!("{registry}/token?scope=repository:{REPOSITORY}:pull");
    let token: serde_json::Value = client
        .get(&token_url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| fail("the registry's pull token", e))?
        .json()
        .await
        .map_err(|e| fail("the registry's pull token", e))?;
    let token = token
        .get("token")
        .and_then(|t| t.as_str())
        .ok_or("the registry sent no pull token")?
        .to_string();
    let blob_url = format!("{registry}/v2/{REPOSITORY}/blobs/sha256:{}", pin.sha256);
    let mut resp = client
        .get(&blob_url)
        .bearer_auth(&token)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| fail("the model download", e))?;
    if resp.url().scheme() != "https" && !(local && loopback(resp.url())) {
        return Err("the model download was redirected away from https".to_string());
    }
    if let Some(len) = resp.content_length()
        && len != pin.size
    {
        return Err(format!(
            "the registry offers {len} bytes, the model is {}: nothing was kept",
            pin.size
        ));
    }
    let mut part = Part::create(dir)?;
    let mut h = Sha256::new();
    let mut n = 0u64;
    progress(0, pin.size);
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| fail("the model download", e))?
    {
        n += chunk.len() as u64;
        if n > pin.size {
            return Err(format!(
                "the download ran past {} bytes: stopped, nothing was kept",
                pin.size
            ));
        }
        h.update(&chunk);
        part.write(&chunk)?;
        progress(n, pin.size);
    }
    check(&hex(&h.finalize()), n, pin)?;
    part.keep(dir)
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `n` bytes as whole megabytes (`148 MB`).
pub fn mb(n: u64) -> String {
    format!("{} MB", (n + 500_000) / 1_000_000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    /// A small fixture and its pin: the production pin is never touched.
    const BODY: &[u8] = b"not a real model, only a test fixture of known bytes\n";

    fn fixture_pin() -> Pin {
        let sum = hex(&Sha256::digest(BODY));
        Pin {
            sha256: Box::leak(sum.into_boxed_str()),
            size: BODY.len() as u64,
        }
    }

    #[test]
    fn the_production_pin_is_the_converted_base_en_file() {
        assert_eq!(PIN.size, 147_964_194);
        assert_eq!(PIN.sha256.len(), 64);
        assert!(LICENSE_TEXT.contains("Copyright (c) 2022 OpenAI"));
        assert_eq!(mb(PIN.size), "148 MB");
    }

    #[test]
    fn a_good_file_is_installed_and_a_bad_one_never_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let pin = fixture_pin();
        let src = tmp.path().join("in.bin");
        std::fs::write(&src, BODY).unwrap();
        let dir = tmp.path().join("models");
        let p = install_from_as(&src, &dir, &pin).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), BODY);
        assert!(installed_as(&dir, &pin));
        assert!(verify_file(&p, &pin).is_ok());
        assert!(
            std::fs::read_to_string(dir.join(LICENSE_FILE))
                .unwrap()
                .contains("OpenAI")
        );
        assert!(remove(&dir).unwrap());
        assert!(!installed_as(&dir, &pin));
        assert!(!remove(&dir).unwrap());

        // Same size, other bytes: refused, nothing left behind.
        let mut bad = BODY.to_vec();
        bad[0] ^= 1;
        std::fs::write(&src, &bad).unwrap();
        let e = install_from_as(&src, &dir, &pin).unwrap_err();
        assert!(e.contains("SHA-256"), "{e}");
        assert!(!model_path(&dir).exists());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "no part file");
        // Wrong size: refused before any copy.
        std::fs::write(&src, b"short").unwrap();
        assert!(install_from_as(&src, &dir, &pin).is_err());
        // An installed file changed later fails verification.
        std::fs::write(model_path(&dir), &bad).unwrap();
        assert!(verify_file(&model_path(&dir), &pin).is_err());
    }

    #[test]
    fn the_registry_override_is_https_or_loopback_http() {
        assert_eq!(registry(None).unwrap(), REGISTRY);
        assert_eq!(registry(Some(" ")).unwrap(), REGISTRY);
        assert_eq!(
            registry(Some("http://127.0.0.1:9/")).unwrap(),
            "http://127.0.0.1:9"
        );
        assert!(registry(Some("https://mirror.example")).is_ok());
        assert!(registry(Some("http://mirror.example")).is_err());
        assert!(registry(Some("file:///tmp/x")).is_err());
    }

    /// Serves the token and the blob on 127.0.0.1: `body` for the blob
    /// (with `len` as its Content-Length, none when `None`), the token
    /// required.
    fn serve(body: Vec<u8>, len: Option<usize>, requests: usize) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for _ in 0..requests {
                let Ok((mut s, _)) = l.accept() else { return };
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut first = String::new();
                r.read_line(&mut first).unwrap();
                let mut auth = false;
                loop {
                    let mut line = String::new();
                    r.read_line(&mut line).unwrap();
                    if line
                        .to_ascii_lowercase()
                        .starts_with("authorization: bearer t0k")
                    {
                        auth = true;
                    }
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                }
                let (status, payload, clen) = if first.contains("/token?scope=repository:") {
                    let b = br#"{"token":"t0k"}"#.to_vec();
                    let n = b.len();
                    ("200 OK", b, Some(n))
                } else if first.contains("/blobs/sha256:") && auth {
                    ("200 OK", body.clone(), len)
                } else {
                    ("401 Unauthorized", Vec::new(), Some(0))
                };
                let clen = clen.map_or(String::new(), |n| format!("Content-Length: {n}\r\n"));
                let head = format!("HTTP/1.1 {status}\r\n{clen}Connection: close\r\n\r\n");
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(&payload);
            }
        });
        format!("http://{addr}")
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    #[test]
    fn a_download_from_a_loopback_registry_is_verified_and_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let pin = fixture_pin();
        let reg = serve(BODY.to_vec(), Some(BODY.len()), 2);
        let mut seen = Vec::new();
        let p = rt()
            .block_on(download_as(tmp.path(), &reg, &pin, |d, t| {
                seen.push((d, t))
            }))
            .unwrap();
        assert_eq!(std::fs::read(p).unwrap(), BODY);
        assert_eq!(seen.last(), Some(&(pin.size, pin.size)));
        assert!(tmp.path().join(LICENSE_FILE).exists());
    }

    #[test]
    fn a_wrong_or_oversize_download_is_refused_and_removed() {
        let pin = fixture_pin();
        // The right size, the wrong bytes.
        let tmp = tempfile::tempdir().unwrap();
        let mut bad = BODY.to_vec();
        bad[3] ^= 1;
        let reg = serve(bad, Some(BODY.len()), 2);
        let e = rt()
            .block_on(download_as(tmp.path(), &reg, &pin, |_, _| {}))
            .unwrap_err();
        assert!(e.contains("SHA-256"), "{e}");
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
        let mut big = BODY.to_vec();
        big.extend_from_slice(b"and then some more bytes");
        // A larger size offered: refused before anything is written.
        let tmp = tempfile::tempdir().unwrap();
        let reg = serve(big.clone(), Some(big.len()), 2);
        let e = rt()
            .block_on(download_as(tmp.path(), &reg, &pin, |_, _| {}))
            .unwrap_err();
        assert!(e.contains("nothing was kept"), "{e}");
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
        // No size given and more sent: cut off past the pinned size.
        let tmp = tempfile::tempdir().unwrap();
        let reg = serve(big, None, 2);
        let e = rt()
            .block_on(download_as(tmp.path(), &reg, &pin, |_, _| {}))
            .unwrap_err();
        assert!(e.contains("ran past"), "{e}");
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
    }
}
