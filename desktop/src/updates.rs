use crate::client::Result;
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::signature::{ED25519, UnparsedPublicKey};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::Duration;

const RELEASE: &str = "https://github.com/DovieW/request-help/releases";

#[derive(Deserialize)]
struct Manifest {
    version: Version,
    targets: BTreeMap<String, Artifact>,
}

#[derive(Deserialize)]
struct Artifact {
    asset: String,
    sha256: String,
}

fn fetch(url: &str, maximum: usize) -> Result<Vec<u8>> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .max_redirects(4)
        .build()
        .into();
    let response = agent.get(url).call()?;
    let mut bytes = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(maximum as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > maximum {
        return Err("GitHub update exceeded its expected size".into());
    }
    Ok(bytes)
}

fn platform() -> String {
    if cfg!(target_os = "macos") {
        return "macos-universal".into();
    }
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

pub fn check() -> Result<String> {
    let Some(public_key) = option_env!("REQUEST_HELP_UPDATE_KEY") else {
        return Ok(
            "Ask Dovie for the latest installer. This family build uses manual updates.".into(),
        );
    };
    let raw = fetch(&format!("{RELEASE}/latest/download/latest.json"), 65536)?;
    let signature = fetch(&format!("{RELEASE}/latest/download/latest.json.sig"), 256)?;
    let signature = STANDARD.decode(std::str::from_utf8(&signature)?.trim())?;
    UnparsedPublicKey::new(&ED25519, STANDARD.decode(public_key)?)
        .verify(&raw, &signature)
        .map_err(|_| "Invalid release signature")?;
    let manifest: Manifest = serde_json::from_slice(&raw)?;
    if manifest.version <= Version::parse(env!("CARGO_PKG_VERSION"))? {
        return Ok("The app is up to date.".into());
    }
    let artifact = manifest
        .targets
        .get(&platform())
        .ok_or("Update is unavailable for this OS")?;
    if artifact.asset.is_empty()
        || !artifact
            .asset
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        || artifact.asset.starts_with('.')
    {
        return Err("Invalid release asset name".into());
    }
    let bytes = fetch(
        &format!(
            "{RELEASE}/download/v{}/{}",
            manifest.version, artifact.asset
        ),
        32 * 1024 * 1024,
    )?;
    if format!("{:x}", Sha256::digest(&bytes)) != artifact.sha256 {
        return Err("Release failed its integrity check".into());
    }
    let current = std::env::current_exe()?;
    let directory = crate::client::data_directory()?;
    let temp = tempfile::Builder::new()
        .prefix("update-")
        .tempdir_in(directory)?;
    let replacement = temp.path().join("release");
    fs::write(&replacement, bytes)?;
    let helper = temp
        .path()
        .join(if cfg!(windows) { "apply.exe" } else { "apply" });
    fs::copy(&current, &helper)?;
    let mut process = Command::new(helper);
    process.arg("--apply-update").arg(&current).arg(replacement);
    let retained = temp.keep();
    if let Err(error) = process.spawn() {
        let _ = fs::remove_dir_all(retained);
        return Err(error.into());
    }
    std::process::exit(0);
}

pub fn apply() -> Result<()> {
    let mut args = std::env::args_os().skip(2);
    let current = PathBuf::from(args.next().ok_or("Missing installed executable")?);
    let replacement = PathBuf::from(args.next().ok_or("Missing update")?);
    if cfg!(target_os = "macos") {
        return replace_mac_bundle(&current, &replacement);
    }
    let directory = current.parent().ok_or("Missing install directory")?;
    let stage = tempfile::Builder::new()
        .prefix("request-help-next-")
        .tempdir_in(directory)?;
    let next = stage.path().join("app");
    fs::copy(&replacement, &next)?;
    #[cfg(unix)]
    fs::set_permissions(&next, fs::metadata(&current)?.permissions())?;
    let previous = stage.path().join("previous");
    for _ in 0..40 {
        if fs::rename(&current, &previous).is_ok() {
            if let Err(error) = fs::rename(&next, &current) {
                fs::rename(previous, &current)?;
                let _ = Command::new(current).spawn();
                return Err(error.into());
            }
            if let Err(error) = Command::new(&current).spawn() {
                fs::remove_file(&current)?;
                fs::rename(previous, &current)?;
                let _ = Command::new(current).spawn();
                return Err(error.into());
            }
            return Ok(());
        }
        thread::sleep(Duration::from_millis(250));
    }
    let _ = Command::new(current).spawn();
    Err("Could not replace the installed app".into())
}

fn replace_mac_bundle(executable: &Path, archive: &Path) -> Result<()> {
    let bundle = executable
        .ancestors()
        .find(|p| p.extension().is_some_and(|e| e == "app"))
        .ok_or("The app is not installed in a macOS bundle")?;
    let stage = tempfile::Builder::new()
        .prefix("request-help-next-")
        .tempdir_in(bundle.parent().ok_or("Missing install directory")?)?;
    if !Command::new("/usr/bin/ditto")
        .args(["-x", "-k"])
        .arg(archive)
        .arg(stage.path())
        .status()?
        .success()
    {
        return Err("Could not unpack the macOS update".into());
    }
    let next = stage
        .path()
        .join(bundle.file_name().ok_or("Missing bundle name")?);
    if !Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(&next)
        .status()?
        .success()
    {
        return Err("macOS rejected the update signature".into());
    }
    let previous = stage.path().join("previous.app");
    fs::rename(bundle, &previous)?;
    if let Err(error) = fs::rename(next, bundle) {
        fs::rename(previous, bundle)?;
        let _ = Command::new("/usr/bin/open").arg(bundle).spawn();
        return Err(error.into());
    }
    if !Command::new("/usr/bin/open")
        .arg(bundle)
        .status()?
        .success()
    {
        fs::remove_dir_all(bundle)?;
        fs::rename(previous, bundle)?;
        let _ = Command::new("/usr/bin/open").arg(bundle).spawn();
        return Err("macOS could not launch the update".into());
    }
    Ok(())
}
