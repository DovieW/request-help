use directories::ProjectDirs;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Deserialize)]
struct Profile {
    api: String,
    setup: String,
}

#[derive(Deserialize)]
struct Enrollment {
    token: String,
}

#[derive(Deserialize)]
pub struct Request {
    pub id: i64,
    pub direction: String,
    pub status: String,
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
pub struct Grant {
    pub mode: String,
    pub expires: u64,
}

#[derive(Deserialize)]
pub struct State {
    pub requests: Vec<Request>,
    pub grant: Option<Grant>,
    pub server_time: u64,
}

#[derive(Deserialize)]
struct AgentManifest {
    binary_sha256: String,
    config_sha256: String,
    args: Vec<String>,
}

pub fn data_path() -> Result<PathBuf> {
    let project = ProjectDirs::from("dev", "DovieW", "Request Help").ok_or("No app data folder")?;
    Ok(project.data_local_dir().to_path_buf())
}

fn location() -> Result<PathBuf> {
    let path = data_path()?;
    fs::create_dir_all(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(path)
}

fn settings() -> Result<keyring::Entry> {
    Ok(keyring::Entry::new("dev.doview.request-help", "device")?)
}

pub fn credential_present() -> Result<bool> {
    match settings()?.get_password() {
        Ok(_) => Ok(true),
        Err(keyring::Error::NoEntry) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub fn delete_credential() -> Result<()> {
    match settings()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub fn uninstall_pending() -> bool {
    data_path().is_ok_and(|path| path.join("uninstalling").exists())
}

fn http() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(12)))
        .max_redirects(0);
    #[cfg(windows)]
    let config = config.tls_config(
        ureq::tls::TlsConfig::builder()
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build(),
    );
    config.build().into()
}

pub fn enroll(file: &Path) -> Result<()> {
    if uninstall_pending() {
        return Err("Uninstall is in progress".into());
    }
    let input = fs::File::open(file)
        .map_err(|error| format!("Could not open the setup profile. {error}"))?;
    let profile: Profile = serde_json::from_reader(input.take(8192)).map_err(|error| {
        format!("The selected file is not a valid Request Help profile. {error}")
    })?;
    let api = profile.api.trim_end_matches('/');
    let uri = api
        .parse::<ureq::http::Uri>()
        .map_err(|_| "The setup profile has an invalid server address")?;
    if uri.scheme_str() != Some("https")
        || uri.host().is_none()
        || uri.path() != "/"
        || uri.query().is_some()
        || uri.authority().is_some_and(|a| a.as_str().contains('@'))
    {
        return Err("Setup profile must point to an HTTPS origin".into());
    }
    if load().is_ok() {
        return Err("This app already has a device profile".into());
    }
    let entry = settings()?;
    match entry.get_password() {
        Err(keyring::Error::NoEntry) => {}
        Ok(_) => return Err("This app already has a device profile".into()),
        Err(error) => {
            return Err(format!("Unlock your system credential store first: {error}").into());
        }
    }
    let mut response = http()
        .post(format!("{api}/api/device/enroll"))
        .send_json(json!({"setup": profile.setup}))
        .map_err(|error| match error {
            ureq::Error::StatusCode(401) => "The support server rejected the setup profile. It may have expired or already been used.".to_string(),
            _ => format!("Enrollment request failed. {error}"),
        })?;
    let enrollment: Enrollment = response.body_mut().read_json().map_err(|error| {
        format!("Could not read the support server’s enrollment response. {error}")
    })?;
    entry
        .set_password(&json!({"api": api, "token": enrollment.token}).to_string())
        .map_err(|error| {
            format!(
                "The server enrolled this computer, but the credential could not be saved. {error}"
            )
        })?;
    Ok(())
}

#[derive(Deserialize)]
pub struct Client {
    api: String,
    token: String,
}

pub fn load() -> Result<Client> {
    Ok(serde_json::from_str(&settings()?.get_password()?)?)
}

impl Client {
    pub fn state(&self) -> Result<State> {
        let mut response = self.download("state")?;
        Ok(response.body_mut().read_json()?)
    }

    fn download(&self, route: &str) -> Result<ureq::http::Response<ureq::Body>> {
        Ok(http()
            .get(format!("{}/api/device/{route}", self.api))
            .header("Authorization", format!("Bearer {}", self.token))
            .call()?)
    }

    pub fn send(&self, route: &str, data: Value) -> Result<()> {
        http()
            .post(format!("{}/api/device/{route}", self.api))
            .header("Authorization", format!("Bearer {}", self.token))
            .send_json(data)?;
        Ok(())
    }
}

fn platform() -> String {
    let os = if cfg!(target_os = "macos") {
        "macos"
    } else {
        std::env::consts::OS
    };
    format!("{os}-{}", std::env::consts::ARCH)
}

fn download_checked(
    client: &Client,
    route: &str,
    expected: &str,
    path: &Path,
    limit: u64,
) -> Result<()> {
    let response = client.download(route)?;
    let mut stream = response.into_body().into_reader().take(limit + 1);
    let mut file = fs::File::create(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0; 32768];
    let mut size = 0;
    loop {
        let count = stream.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        size += count as u64;
        if size > limit {
            return Err("Agent download is larger than expected".into());
        }
        digest.update(&buffer[..count]);
        file.write_all(&buffer[..count])?;
    }
    if format!("{:x}", digest.finalize()) != expected {
        return Err("Agent download failed its integrity check".into());
    }
    Ok(())
}

pub fn start() -> Result<()> {
    if uninstall_pending() {
        return Err("Uninstall is in progress".into());
    }
    let executable = std::env::current_exe()?;
    let state = load()?.state()?;
    let grant = state.grant.ok_or("No access window is open")?;
    let path = location()?.join("stop");
    if path.exists() {
        let stopped = fs::read_to_string(&path)?;
        if stopped == grant.expires.to_string() {
            return Err("End the previous access window before starting again".into());
        }
    }
    #[cfg(windows)]
    let executable = {
        let helper = location()?.join("session-supervisor.exe");
        if let Err(error) = fs::copy(executable, &helper) {
            if error.raw_os_error() == Some(32) {
                return Ok(());
            }
            return Err(error.into());
        }
        helper
    };
    Command::new(executable)
        .arg("--supervise")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

pub fn end() -> Result<()> {
    let path = location()?.join("stop");
    let saved = fs::read_to_string(location()?.join("current-grant")).unwrap_or_default();
    fs::write(path, saved)?;
    load()?.send("end", json!({}))
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub fn supervise() -> Result<()> {
    if uninstall_pending() {
        return Ok(());
    }
    let root = location()?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join("agent.lock"))?;
    if let Err(error) = fs2::FileExt::try_lock_exclusive(&lock) {
        if error.kind() == std::io::ErrorKind::WouldBlock {
            return Ok(());
        }
        return Err(error.into());
    }
    let _ = fs::remove_file(root.join("agent-error"));
    let client = load()?;
    let initial = client.state()?;
    let grant = initial.grant.ok_or("No active support window")?;
    let deadline =
        Instant::now() + Duration::from_secs(grant.expires.saturating_sub(initial.server_time));
    let fingerprint = grant.expires.to_string();
    fs::write(root.join("current-grant"), &fingerprint)?;
    let stopped = || {
        root.join("uninstalling").exists()
            || fs::read_to_string(root.join("stop")).ok().as_deref() == Some(&fingerprint)
    };
    if stopped() || Instant::now() >= deadline {
        return Ok(());
    }
    let base = format!("agent/{}", platform());
    let mut response = client.download(&format!("{base}/manifest.json"))?;
    let manifest: AgentManifest = response.body_mut().with_config().limit(8192).read_json()?;
    let stage = tempfile::Builder::new()
        .prefix("agent-")
        .tempdir_in(&root)?;
    let filename = if cfg!(windows) {
        "meshagent.exe"
    } else {
        "meshagent"
    };
    let staged_binary = stage.path().join(filename);
    download_checked(
        &client,
        &format!("{base}/{filename}"),
        &manifest.binary_sha256,
        &staged_binary,
        32 * 1024 * 1024,
    )?;
    download_checked(
        &client,
        &format!("{base}/meshagent.msh"),
        &manifest.config_sha256,
        &stage.path().join("meshagent.msh"),
        16 * 1024,
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&staged_binary, fs::Permissions::from_mode(0o700))?;
    }
    if stopped() || Instant::now() >= deadline {
        return Ok(());
    }
    if client.state()?.grant.as_ref() != Some(&grant) {
        return Err("Access was revoked before MeshAgent started".into());
    }
    if stopped() {
        return Ok(());
    }
    let runtime = root.join("agent-runtime");
    fs::create_dir_all(&runtime)?;
    let binary = runtime.join(filename);
    fs::rename(staged_binary, &binary)?;
    fs::rename(
        stage.path().join("meshagent.msh"),
        runtime.join("meshagent.msh"),
    )?;
    #[cfg(windows)]
    use std::os::windows::process::CommandExt;
    let mut command = Command::new(binary);
    command
        .args(manifest.args)
        .current_dir(runtime)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    let mut agent = Running(command.spawn()?);
    let mut next_poll = Instant::now() + Duration::from_secs(4);
    loop {
        if stopped() || Instant::now() >= deadline || agent.0.try_wait()?.is_some() {
            break;
        }
        if Instant::now() >= next_poll {
            match client.state() {
                Ok(state)
                    if state.grant.as_ref() == Some(&grant)
                        && state.server_time < grant.expires => {}
                _ => break,
            }
            next_poll = Instant::now() + Duration::from_secs(4);
        }
        thread::sleep(Duration::from_millis(200));
    }
    drop(agent);
    let _ = client.send("end", json!({}));
    Ok(())
}

pub(crate) fn data_directory() -> Result<PathBuf> {
    location()
}
