//! `eay-gateway update`: replaces this binary with the latest release. Nothing downloaded touches
//! the disk or runs before its checksum and its minisign signature are verified.
//!
//! A gateway that is running from this binary sees the restart marker, waits until no agent is
//! working and starts itself again (see `replaced` in main.rs).

use minisign_verify::{PublicKey, Signature};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

const RELEASES: &str = "https://github.com/Eay-Core/eay-core/releases";
/// The key the release workflow signs with. Apps that install the gateway carry the same one.
const RELEASE_KEY: &str = include_str!("../release-key.pub");
const VERSION: &str = env!("CARGO_PKG_VERSION");

pub async fn run(exe: &Path) -> i32 {
    match update(exe, RELEASES, RELEASE_KEY).await {
        Ok(msg) => {
            println!("{msg}");
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

/// This program's file, with links resolved so an update replaces the binary and not the link.
/// Read it at startup: once the file is replaced, Linux reports a path that no longer exists.
pub fn this_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    if cfg!(windows) {
        return Some(exe);
    }
    Some(exe.canonicalize().unwrap_or(exe))
}

/// Touched after an update, next to the binary.
pub fn restart_marker(exe: &Path) -> PathBuf {
    exe.with_file_name("eay-gateway.restart")
}

fn is_homebrew(exe: &Path) -> bool {
    exe.components().any(|c| c.as_os_str() == "Cellar")
}

/// The release file for this platform.
fn asset() -> Result<String, String> {
    let arch = std::env::consts::ARCH;
    Ok(match std::env::consts::OS {
        "macos" => format!("eay-gateway-{arch}-apple-darwin"),
        "linux" => format!("eay-gateway-{arch}-unknown-linux-musl"),
        "windows" => format!("eay-gateway-{arch}-pc-windows-msvc.exe"),
        other => return Err(format!("there are no releases for {other}")),
    })
}

fn parse_version(v: &str) -> Option<(u32, u32, u32)> {
    let mut parts = v.trim().trim_start_matches('v').splitn(3, '.').map(|p| p.parse().ok());
    Some((parts.next()??, parts.next()??, parts.next()??))
}

async fn update(exe: &Path, releases: &str, key: &str) -> Result<String, String> {
    if is_homebrew(exe) {
        return Err("this eay-gateway was installed with Homebrew. Update it with: brew upgrade nannndev/tap/eay-gateway".into());
    }
    let key = PublicKey::decode(key).map_err(|_| "this build has no release signing key, so it cannot verify an update")?;
    let asset = asset()?;
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())?;

    // `latest` redirects to `tag/<version>`; unlike the GitHub API it has no hourly limit.
    let latest = get(&client, &format!("{releases}/latest")).await?;
    let tag = latest.url().path_segments().and_then(|mut s| s.next_back()).unwrap_or_default().to_string();
    let newest = parse_version(&tag).ok_or("could not find the latest release")?;
    if parse_version(VERSION).is_some_and(|current| newest <= current) {
        return Ok(format!("eay-gateway {VERSION} is up to date"));
    }

    eprintln!("Downloading eay-gateway {tag}…");
    let file = |name: &str| format!("{releases}/download/{tag}/{name}");
    let sums = text(get(&client, &file("SHA256SUMS.txt")).await?).await?;
    let signature = text(get(&client, &file(&format!("{asset}.minisig"))).await?).await?;
    let binary = get(&client, &file(&asset)).await?.bytes().await.map_err(offline)?;
    verify(&binary, &asset, &sums, &signature, &key)?;
    replace(exe, &binary, tag.trim_start_matches('v'))?;
    std::fs::write(restart_marker(exe), "").map_err(|e| format!("updated, but a running gateway could not be told: {e}"))?;
    Ok(format!("Updated to eay-gateway {tag}. A running gateway switches to it once no agent is working."))
}

fn offline(e: reqwest::Error) -> String {
    format!("could not reach GitHub: {e}")
}

async fn get(client: &reqwest::Client, url: &str) -> Result<reqwest::Response, String> {
    let resp = client.get(url).send().await.map_err(offline)?;
    if !resp.status().is_success() {
        return Err(format!("{url} answered {}", resp.status()));
    }
    Ok(resp)
}

async fn text(resp: reqwest::Response) -> Result<String, String> {
    resp.text().await.map_err(offline)
}

fn verify(binary: &[u8], asset: &str, sums: &str, signature: &str, key: &PublicKey) -> Result<(), String> {
    let expected = sums.lines().find_map(|l| {
        let mut words = l.split_whitespace();
        let hash = words.next()?;
        (words.next()?.trim_start_matches('*') == asset).then_some(hash)
    });
    if expected != Some(format!("{:x}", Sha256::digest(binary)).as_str()) {
        return Err("the download does not match its checksum; nothing was changed".into());
    }
    Signature::decode(signature)
        .and_then(|s| key.verify(binary, &s, false))
        .map_err(|_| "the download is not signed by the eay-core release key; nothing was changed".into())
}

/// Puts a verified binary in place of `exe` in one step, so there is always a complete file there.
fn replace(exe: &Path, binary: &[u8], version: &str) -> Result<(), String> {
    let new = exe.with_file_name(format!(".eay-gateway-{}{}", std::process::id(), std::env::consts::EXE_SUFFIX));
    let result = write_executable(&new, binary)
        .map_err(|e| format!("cannot write to {}: {e}", new.parent().unwrap_or(exe).display()))
        // The signature does not say which version it covers, so an old release served as the
        // latest one would pass; the binary itself knows.
        .and_then(|()| match std::process::Command::new(&new).arg("--version").output() {
            Ok(out) if String::from_utf8_lossy(&out.stdout).trim() == format!("eay-gateway {version}") => Ok(()),
            _ => Err(format!("the download is not a working eay-gateway {version}; nothing was changed")),
        })
        .and_then(|()| swap(&new, exe).map_err(|e| format!("cannot replace {}: {e}", exe.display())));
    if result.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    result
}

fn write_executable(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, bytes)?;
    #[cfg(unix)]
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    Ok(())
}

#[cfg(not(windows))]
fn swap(new: &Path, exe: &Path) -> std::io::Result<()> {
    std::fs::rename(new, exe)
}

/// Windows cannot overwrite a program that is running, but it can rename it.
#[cfg(windows)]
fn swap(new: &Path, exe: &Path) -> std::io::Result<()> {
    let old = exe.with_extension("old");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(exe, &old)?;
    std::fs::rename(new, exe).inspect_err(|_| {
        let _ = std::fs::rename(&old, exe);
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use axum::{response::Redirect, routing::get, Router};

    // minisign's published example: the key, and its signature over the four bytes `test`.
    const KEY: &str = "untrusted comment: minisign public key\nRWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
    const SIGNED: &[u8] = b"test";
    const SIGNATURE: &str = "untrusted comment: signature from minisign secret key
RUQf6LRCGA9i559r3g7V1qNyJDApGip8MfqcadIgT9CuhV3EMhHoN1mGTkUidF/z7SrlQgXdy8ofjb7bNJJylDOocrCo8KLzZwo=
trusted comment: timestamp:1633700835\tfile:test\tprehashed
wLMDjy9FLAuxZ3q4NlEvkgtyhrr0gtTu6KC4KBJdITbbOeAi1zBIYo0v4iTgt8jJpIidRJnp94ABQkJAgAooBQ==";

    fn sums(bytes: &[u8]) -> String {
        format!("{:x}  {}\n", Sha256::digest(bytes), asset().unwrap())
    }

    fn check(binary: &[u8], sums: &str, signature: &str) -> Result<(), String> {
        verify(binary, &asset().unwrap(), sums, signature, &PublicKey::decode(KEY).unwrap())
    }

    /// A release server whose latest version is 9.9.9.
    async fn release(binary: &[u8], sums: String, signature: &str) -> String {
        let (binary, signature, asset) = (binary.to_vec(), signature.to_string(), asset().unwrap());
        let app = Router::new()
            .route("/latest", get(|| async { Redirect::to("/tag/v9.9.9") }))
            .route("/tag/v9.9.9", get(|| async { "" }))
            .route("/download/v9.9.9/SHA256SUMS.txt", get(move || async move { sums }))
            .route(&format!("/download/v9.9.9/{asset}.minisig"), get(move || async move { signature }))
            .route(&format!("/download/v9.9.9/{asset}"), get(move || async move { binary }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        url
    }

    fn installed() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("eay-gateway");
        std::fs::write(&exe, "old").unwrap();
        (dir, exe)
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn accepts_only_the_signed_bytes_with_the_right_checksum() {
        assert_eq!(check(SIGNED, &sums(SIGNED), SIGNATURE), Ok(()));
        assert!(check(b"Test", &sums(b"Test"), SIGNATURE).unwrap_err().contains("not signed"));
        assert!(check(SIGNED, &sums(b"Test"), SIGNATURE).unwrap_err().contains("checksum"));
        assert!(check(SIGNED, "", SIGNATURE).unwrap_err().contains("checksum"));
        assert!(check(SIGNED, &sums(SIGNED), "").unwrap_err().contains("not signed"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_download_with_a_bad_signature_or_checksum_never_runs() {
        let (dir, exe) = installed();
        let ran = dir.path().join("ran");
        let evil = format!("#!/bin/sh\ntouch '{}'\necho eay-gateway 9.9.9\n", ran.display());
        for sums in [sums(evil.as_bytes()), sums(SIGNED)] {
            let url = release(evil.as_bytes(), sums, SIGNATURE).await;
            assert!(update(&exe, &url, KEY).await.unwrap_err().contains("nothing was changed"));
        }
        assert_eq!(files(dir.path()), ["eay-gateway"]);
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
    }

    #[tokio::test]
    async fn a_signed_file_that_is_not_the_promised_version_is_not_installed() {
        let (dir, exe) = installed();
        let url = release(SIGNED, sums(SIGNED), SIGNATURE).await;
        assert!(update(&exe, &url, KEY).await.unwrap_err().contains("not a working eay-gateway 9.9.9"));
        assert_eq!(files(dir.path()), ["eay-gateway"]);
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
    }

    #[cfg(unix)]
    #[test]
    fn replaces_the_binary_when_the_new_one_reports_its_version() {
        let (dir, exe) = installed();
        let new = b"#!/bin/sh\necho eay-gateway 9.9.9\n";
        replace(&exe, new, "9.9.9").unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), new);
        assert_eq!(files(dir.path()), ["eay-gateway"]);
        assert!(replace(&exe, new, "9.9.8").is_err());
    }

    #[tokio::test]
    async fn homebrew_installs_are_left_to_homebrew() {
        let exe = Path::new("/opt/homebrew/Cellar/eay-gateway/0.19.0/bin/eay-gateway");
        assert!(update(exe, "http://127.0.0.1:9", KEY).await.unwrap_err().contains("brew upgrade nannndev/tap/eay-gateway"));
    }

    #[tokio::test]
    async fn a_build_without_a_signing_key_does_not_update() {
        let (_dir, exe) = installed();
        assert!(update(&exe, "http://127.0.0.1:9", "REPLACE_ME").await.unwrap_err().contains("no release signing key"));
    }

    #[test]
    fn versions_compare_by_number() {
        assert!(parse_version("v0.20.0") > parse_version("0.9.9"));
        assert_eq!(parse_version("releases"), None);
    }
}
