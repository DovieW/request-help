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
    pub expires: u64,
}

#[derive(Clone, Deserialize)]
pub struct Grant {
    pub id: String,
    pub mode: String,
    pub expires: u64,
    #[serde(default)]
    pub desktop: String,
    #[serde(default)]
    pub files: String,
    pub files_id: Option<String>,
    #[serde(default)]
    pub managed: bool,
}

impl Grant {
    pub fn description(&self, now: u64) -> String {
        let remaining = self.expires.saturating_sub(now).div_ceil(60);
        let duration = match remaining {
            0..=59 => format!("{remaining} min"),
            60 => "1 hour".to_owned(),
            1440 => "1 day".to_owned(),
            minutes if minutes % 1440 == 0 => format!("{} days", minutes / 1440),
            minutes if minutes < 1440 && minutes % 60 == 0 => format!("{} hours", minutes / 60),
            61..=1439 => format!("{} h {} min", remaining / 60, remaining % 60),
            _ => format!(
                "{} d {} h {} min",
                remaining / 1440,
                remaining / 60 % 24,
                remaining % 60
            ),
        };
        if matches!(self.files.as_str(), "requested" | "approved" | "opening") {
            return format!("Desktop control paused. Access ends in {duration}.");
        }
        let status = match self.desktop.as_str() {
            "ready" => "Ready for Dovie to connect.",
            "opening" if self.mode == "attended" => "Approve the screen request when it appears.",
            "opening" => "Waiting for Dovie to connect.",
            "connected" => "Dovie can see and control this screen.",
            "disconnected" => "Desktop disconnected. Access is still allowed.",
            "offline" => "Agent offline. End access and ask Dovie to check the network.",
            "mismatch" => "Computer identity changed. Ask for a new invitation.",
            "checking" => "Checking the connection…",
            _ => "Starting the support app…",
        };
        let mode = if self.mode == "timed" {
            "Timed"
        } else {
            "Attended"
        };
        format!("{status}\n{mode} access ends in {duration}.")
    }

    pub fn file_message(&self) -> &'static str {
        match self.files.as_str() {
            "pausing" => "Pausing desktop control before you answer a file request.",
            "requested" => {
                "Allow Dovie to browse, copy, edit and delete files in your folders for up to 30 min?"
            }
            "approved" | "opening" => {
                "File access approved. Confirm the separate Files prompt when it appears."
            }
            "connected" => "Dovie can manage files in your accessible folders.",
            _ => "",
        }
    }
}

#[derive(Deserialize)]
pub struct Recent {
    pub status: String,
    pub expires: u64,
}

#[derive(Deserialize)]
pub struct State {
    pub requests: Vec<Request>,
    pub grant: Option<Grant>,
    pub server_time: u64,
    pub recent: Option<Recent>,
    #[serde(default)]
    pub preparing: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dismiss {
    Decline(i64),
    Cancel(i64),
}

impl State {
    pub fn dismiss_request(&self) -> Option<Dismiss> {
        let ready = self.ready_request();
        self.requests.iter().find_map(|r| {
            if r.expires <= self.server_time || ready.is_some_and(|id| r.id != id) {
                return None;
            }
            match (r.direction.as_str(), r.status.as_str()) {
                ("outgoing", "pending") => Some(Dismiss::Decline(r.id)),
                ("incoming", "pending" | "accepted") => Some(Dismiss::Cancel(r.id)),
                _ => None,
            }
        })
    }

    pub fn ready_request(&self) -> Option<i64> {
        self.requests
            .iter()
            .find(|r| {
                r.expires > self.server_time
                    && matches!(
                        (r.direction.as_str(), r.status.as_str()),
                        ("outgoing", "pending") | ("incoming", "accepted")
                    )
            })
            .map(|r| r.id)
    }

    pub fn notification(&self) -> Option<String> {
        if let Some(grant) = &self.grant {
            return (grant.mode == "timed" && grant.files == "requested")
                .then(|| grant.files_id.as_ref().map(|id| format!("files-{id}")))
                .flatten();
        }
        self.ready_request().map(|id| id.to_string())
    }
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
        .user_agent(concat!("RequestHelp/", env!("CARGO_PKG_VERSION")))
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
    if option_env!("REQUEST_HELP_ORIGIN").is_some_and(|fixed| api != fixed) {
        return Err("This profile was issued by a different support server.".into());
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

#[derive(Clone, Deserialize)]
pub struct Client {
    api: String,
    token: String,
}

pub fn load() -> Result<Client> {
    Ok(serde_json::from_str(&settings()?.get_password()?)?)
}

pub fn claim(ticket: &str) -> Result<(Client, Grant)> {
    #[derive(Deserialize)]
    struct Claim {
        token: String,
        grant: Grant,
    }
    let api = option_env!("REQUEST_HELP_ORIGIN")
        .ok_or("This build cannot join an invitation. Ask Dovie for a fresh download.")?;
    let uri = api.parse::<ureq::http::Uri>()?;
    if uri.scheme_str() != Some("https")
        || uri.host().is_none()
        || uri.path() != "/"
        || uri.query().is_some()
        || uri.authority().is_some_and(|a| a.as_str().contains('@'))
        || api.ends_with('/')
    {
        return Err("Invalid support service address.".into());
    }
    let mut response = http()
        .post(format!("{api}/api/device/claim"))
        .send_json(json!({"ticket":ticket,"attended":true}))
        .map_err(|err| match err {
            ureq::Error::StatusCode(410) => {
                "This invitation has expired or was used. Ask Dovie for another link."
            }
            ureq::Error::StatusCode(429) => "Please wait a minute and try again.",
            _ => "Couldn’t reach Dovie’s support service. Check your connection and try again.",
        })?;
    let claim: Claim = response.body_mut().read_json()?;
    Ok((
        Client {
            api: api.to_owned(),
            token: claim.token,
        },
        claim.grant,
    ))
}

impl Client {
    pub fn state(&self) -> Result<State> {
        let mut response = self.download("state", None)?;
        Ok(response.body_mut().read_json()?)
    }

    fn download(
        &self,
        route: &str,
        grant: Option<&str>,
    ) -> Result<ureq::http::Response<ureq::Body>> {
        let mut req = http()
            .get(format!("{}/api/device/{route}", self.api))
            .header("Authorization", format!("Bearer {}", self.token));
        if let Some(id) = grant {
            req = req.header("X-Request-Help-Grant", id);
        }
        Ok(req.call()?)
    }

    pub fn send(&self, route: &str, data: Value) -> Result<()> {
        self.post(route, data)?;
        Ok(())
    }

    pub fn post(&self, route: &str, data: Value) -> Result<ureq::http::Response<ureq::Body>> {
        Ok(http()
            .post(format!("{}/api/device/{route}", self.api))
            .header("Authorization", format!("Bearer {}", self.token))
            .send_json(data)?)
    }

    pub fn grant(&self, mut data: Value) -> Result<Grant> {
        data["protocol"] = json!(2);
        Ok(self.post("grant", data)?.body_mut().read_json()?)
    }

    pub fn finish(&self, id: &str) -> Result<()> {
        self.send("end", json!({"grant":id}))
    }

    pub fn unpair(&self) -> Result<()> {
        let id = self.state()?.grant.map(|grant| grant.id);
        self.send("end", json!({"grant":id, "unpair":true}))
    }

    pub fn files(&self, id: &str, prompt: &str, action: &str) -> Result<()> {
        self.send("files", json!({"grant":id,"prompt":prompt,"action":action}))
    }

    #[cfg(windows)]
    pub fn keep(&self, id: &str) -> Result<()> {
        if credential_present()? || uninstall_pending() {
            return Err("An installation already exists. Use it for future help.".into());
        }
        let reply = self.download("installer", Some(id)).map_err(|error| {
            if matches!(
                error.downcast_ref::<ureq::Error>(),
                Some(ureq::Error::StatusCode(409))
            ) {
                "Wait for Dovie to disconnect and try again.".into()
            } else {
                error
            }
        })?;
        let expected = reply
            .headers()
            .get("X-Content-SHA256")
            .ok_or("No installer checksum")?
            .to_str()?
            .to_owned();
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("Request-Help-Windows-x64.exe");
        save_checked(reply, &expected, &path, 32 * 1024 * 1024)?;
        let result = Command::new(path).arg("/S").status()?;
        if !result.success() {
            return Err("The installation did not finish. You can continue this session.".into());
        }
        let credential = settings()?;
        credential.set_password(&json!({"api":self.api,"token":self.token}).to_string())?;
        if let Err(error) = self.send("keep", json!({"grant":id,"keep":true})) {
            credential.delete_credential()?;
            return Err(error);
        }
        let folder = directories::BaseDirs::new()
            .ok_or("No app folder")?
            .data_local_dir()
            .join("Request Help");
        Command::new(folder.join("request-watch.exe"))
            .arg("--watch")
            .arg(folder.join("request-help.exe"))
            .spawn()?;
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
    id: &str,
    expected: &str,
    path: &Path,
    limit: u64,
) -> Result<()> {
    save_checked(client.download(route, Some(id))?, expected, path, limit)
}

fn validate_managed_settings(text: &str, origin: &str) -> Result<()> {
    let host = origin
        .strip_prefix("https://")
        .ok_or("Missing HTTPS origin")?;
    let address = format!("MeshServer=wss://{host}:443/agent.ashx");
    let valid_hash = |line: &str, prefix: &str| {
        line.strip_prefix(prefix)
            .is_some_and(|value| value.len() == 96 && value.bytes().all(|c| c.is_ascii_hexdigit()))
    };
    let lines: Vec<_> = text.lines().collect();
    if lines.len() != 5
        || lines[0] != "MeshName=Request Help"
        || lines[1] != "MeshType=2"
        || !valid_hash(lines[2], "MeshID=0x")
        || !valid_hash(lines[3], "ServerID=")
        || lines[4] != address
    {
        return Err("Unexpected connection settings. Ask Dovie for a new invitation.".into());
    }
    Ok(())
}

fn save_checked(
    response: ureq::http::Response<ureq::Body>,
    expected: &str,
    path: &Path,
    limit: u64,
) -> Result<()> {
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

// Only an attended GUI holds this lease. The OS releases the lock on exit,
// including a crash between the grant response and the next UI refresh.
static ATTENDED: std::sync::Mutex<Option<fs::File>> = std::sync::Mutex::new(None);

fn lease(root: &Path) -> std::io::Result<fs::File> {
    fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join("attended.lock"))
}

pub(crate) fn contended(error: &std::io::Error) -> bool {
    error.raw_os_error() == fs2::lock_contended_error().raw_os_error()
}

fn lease_ended(file: &fs::File) -> bool {
    !matches!(fs2::FileExt::try_lock_exclusive(file),
        Err(ref e) if contended(e))
}

pub fn start(grant: &Grant) -> Result<()> {
    if uninstall_pending() {
        return Err("Uninstall is in progress".into());
    }
    let executable = std::env::current_exe()?;
    let path = location()?.join("stop");
    if path.exists() {
        let stopped = fs::read_to_string(&path)?;
        if stopped == grant.id {
            return Err("End the previous access window before starting again".into());
        }
    }
    #[cfg(windows)]
    let executable = {
        let helper = location()?.join("session-supervisor.exe");
        if let Err(error) = fs::copy(executable, &helper) {
            if error.raw_os_error() == Some(32) {
                return Err("Please wait for the previous session to finish.".into());
            }
            return Err(error.into());
        }
        helper
    };
    if grant.mode == "attended" {
        let mut owner = ATTENDED
            .lock()
            .map_err(|_| "Could not monitor this window.")?;
        if owner.is_none() {
            let file = lease(&location()?)?;
            fs2::FileExt::try_lock_exclusive(&file)?;
            *owner = Some(file);
        }
    }
    fs::write(location()?.join("current-grant"), &grant.id)?;
    Command::new(executable)
        .arg("--supervise")
        .arg(&grant.id)
        .arg(&grant.mode)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

pub fn stop_local(id: &str) -> Result<()> {
    fs::write(location()?.join("stop"), id)?;
    Ok(())
}

pub fn current_grant() -> Option<String> {
    fs::read_to_string(data_path().ok()?.join("current-grant")).ok()
}

struct Running {
    process: Child,
    #[cfg(windows)]
    _job: Option<std::os::windows::io::OwnedHandle>,
}

impl Running {
    fn spawn(command: &mut Command) -> Result<Self> {
        #[allow(unused_mut)]
        let mut run = Self {
            process: command.spawn()?,
            #[cfg(windows)]
            _job: None,
        };
        #[cfg(windows)]
        {
            use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
            use windows_sys::Win32::System::JobObjects::*;
            // The only owned job handle stays in this supervisor. If it crashes,
            // Windows closes that handle and ends the agent process tree.
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle.is_null() {
                    return Err(std::io::Error::last_os_error().into());
                }
                run._job = Some(OwnedHandle::from_raw_handle(handle));
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                if SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    std::mem::size_of_val(&info) as u32,
                ) == 0
                    || AssignProcessToJobObject(handle, run.process.as_raw_handle()) == 0
                {
                    return Err(std::io::Error::last_os_error().into());
                }
            }
        }
        Ok(run)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

pub fn supervise(id: &str, mode: &str) -> Result<()> {
    if uninstall_pending() {
        return Ok(());
    }
    let root = location()?;
    let client = load()?;
    let parent = (mode == "attended").then(|| lease(&root)).transpose()?;
    let result = run_agent(&client, &root, id, || {
        parent.as_ref().is_some_and(lease_ended)
    });
    let _ = client.finish(id);
    result
}

pub fn run_agent(
    client: &Client,
    root: &Path,
    id: &str,
    cancelled: impl Fn() -> bool,
) -> Result<()> {
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join("agent.lock"))?;
    if let Err(error) = fs2::FileExt::try_lock_exclusive(&lock) {
        if contended(&error) {
            return Err("The previous agent is still closing.".into());
        }
        return Err(error.into());
    }
    let _ = fs::remove_file(root.join("agent-error"));
    let initial = client.state()?;
    let grant = initial
        .grant
        .filter(|g| g.id == id)
        .ok_or("This support session has ended")?;
    let deadline =
        Instant::now() + Duration::from_secs(grant.expires.saturating_sub(initial.server_time));
    let stopped = || {
        cancelled()
            || root.join("uninstalling").exists()
            || fs::read_to_string(root.join("stop")).ok().as_deref() == Some(id)
    };
    if stopped() || Instant::now() >= deadline {
        return Ok(());
    }
    let base = format!("agent/{}", platform());
    let mut response = client.download(&format!("{base}/manifest.json"), Some(id))?;
    let manifest: AgentManifest = response.body_mut().with_config().limit(8192).read_json()?;
    if manifest.args.iter().any(|s| s != "run" && s != "connect") {
        return Err("Unexpected agent launch settings.".into());
    }
    if cfg!(windows) && manifest.args != ["connect"] {
        return Err("Only foreground MeshAgent builds are supported.".into());
    }
    if grant.managed && option_env!("REQUEST_HELP_AGENT_SHA256").is_none() {
        return Err("Use the family build from Dovie’s link to start a session.".into());
    }
    if cfg!(windows)
        && option_env!("REQUEST_HELP_AGENT_SHA256")
            .is_some_and(|expected| manifest.binary_sha256 != expected)
    {
        return Err("The support agent changed. Ask Dovie for a new download.".into());
    }
    let stage = tempfile::Builder::new().prefix("agent-").tempdir_in(root)?;
    let filename = if cfg!(windows) {
        "meshagent.exe"
    } else {
        "meshagent"
    };
    let staged_binary = stage.path().join(filename);
    download_checked(
        client,
        &format!("{base}/{filename}"),
        id,
        &manifest.binary_sha256,
        &staged_binary,
        32 * 1024 * 1024,
    )?;
    download_checked(
        client,
        &format!("{base}/meshagent.msh"),
        id,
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
    if client.state()?.grant.as_ref().map(|g| g.id.as_str()) != Some(id) {
        return Err("Access was revoked before MeshAgent started".into());
    }
    if stopped() {
        return Ok(());
    }
    let runtime = if grant.managed {
        // A new invitation group must never inherit another agent's database.
        validate_managed_settings(
            &fs::read_to_string(stage.path().join("meshagent.msh"))?,
            &client.api,
        )?;
        stage.path().to_owned()
    } else {
        let path = root.join("agent-runtime");
        fs::create_dir_all(&path)?;
        fs::rename(staged_binary, path.join(filename))?;
        fs::rename(
            stage.path().join("meshagent.msh"),
            path.join("meshagent.msh"),
        )?;
        path
    };
    let binary = runtime.join(filename);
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
    if stopped() || Instant::now() >= deadline {
        return Ok(());
    }
    let mut agent = Running::spawn(&mut command)?;
    // Never wait on a network call in the process that handles local Stop.
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    let remote = client.clone();
    let session_id = grant.id.clone();
    thread::spawn(move || {
        loop {
            thread::sleep(Duration::from_secs(4));
            let ok = remote.state().is_ok_and(|state| {
                state
                    .grant
                    .is_some_and(|g| g.id == session_id && state.server_time < g.expires)
            });
            if sender.send(ok).is_err() || !ok {
                break;
            }
        }
    });
    let mut contact = Instant::now();
    let mut failure = None;
    loop {
        if stopped() || Instant::now() >= deadline {
            break;
        }
        if let Some(status) = agent.process.try_wait()? {
            if !status.success() {
                failure = Some(
                    "The support agent exited unexpectedly. Ask Dovie to check the connection.",
                );
            }
            break;
        }
        match receiver.try_recv() {
            Ok(true) => contact = Instant::now(),
            Ok(false) | Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
        if contact.elapsed() > Duration::from_secs(17) {
            break;
        }
        thread::sleep(Duration::from_millis(150));
    }
    drop(agent);
    if let Some(message) = failure {
        return Err(message.into());
    }
    Ok(())
}

pub(crate) fn data_directory() -> Result<PathBuf> {
    location()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant() -> Grant {
        serde_json::from_value(json!({"id":"test","mode":"attended","expires":1000})).unwrap()
    }

    #[test]
    fn invitation_is_bound_to_the_trusted_relay() {
        let text = format!(
            "MeshName=Request Help\nMeshType=2\nMeshID=0x{}\nServerID={}\nMeshServer=wss://support.example.test:443/agent.ashx\n",
            "ab".repeat(48),
            "cd".repeat(48)
        );
        let origin = "https://support.example.test";
        assert!(validate_managed_settings(&text, origin).is_ok());
        assert!(validate_managed_settings(&text, "https://different.example.test").is_err());
        assert!(validate_managed_settings(&(text.clone() + "Unexpected=1"), origin).is_err());
        assert!(validate_managed_settings(&text.replace("0xab", "0x"), origin).is_err());
    }

    #[test]
    fn window_exit_ends_attended_lease() {
        let root = tempfile::tempdir().unwrap();
        let owner = lease(root.path()).unwrap();
        fs2::FileExt::try_lock_exclusive(&owner).unwrap();
        let agent = lease(root.path()).unwrap();
        assert!(!lease_ended(&agent));
        drop(owner);
        assert!(lease_ended(&agent));
    }

    #[test]
    fn cancel_or_decline_only_the_displayed_request() {
        let mut state: State = serde_json::from_value(json!({
            "requests":[{"direction":"incoming","status":"pending","id":8,"expires":200}],
            "server_time":100
        }))
        .unwrap();
        assert_eq!(state.dismiss_request(), Some(Dismiss::Cancel(8)));
        state.requests.insert(
            0,
            Request {
                direction: "outgoing".into(),
                status: "pending".into(),
                id: 9,
                expires: 140,
            },
        );
        assert_eq!(state.ready_request(), Some(9));
        assert_eq!(state.dismiss_request(), Some(Dismiss::Decline(9)));
        state.server_time = 150;
        state.requests[1].status = "accepted".into();
        assert_eq!(state.ready_request(), Some(8));
        assert_eq!(state.dismiss_request(), Some(Dismiss::Cancel(8)));
        state.server_time = 200;
        assert_eq!(state.dismiss_request(), None);
    }

    #[test]
    fn timed_files_alert_needs_current_prompt() {
        let mut state: State = serde_json::from_value(json!({
            "requests":[{"direction":"outgoing","status":"pending","id":72,"expires":200}],
            "server_time":100
        }))
        .unwrap();
        assert_eq!(state.notification().as_deref(), Some("72"));
        state.requests[0].direction = "incoming".into();
        assert!(state.ready_request().is_none());
        state.requests[0].status = "accepted".into();
        assert_eq!(state.ready_request(), Some(72));
        state.server_time = 200;
        assert!(state.notification().is_none());
        let mut grant = grant();
        grant.mode = "timed".into();
        grant.files = "requested".into();
        assert!(grant.description(200).contains("paused"));
        assert!(grant.file_message().contains("delete"));
        state.grant = Some(grant);
        assert!(state.notification().is_none());
        state.grant.as_mut().unwrap().files_id = Some("fresh".into());
        assert_eq!(state.notification().as_deref(), Some("files-fresh"));
        state.grant.as_mut().unwrap().mode = "attended".into();
        assert!(state.notification().is_none());
    }

    #[test]
    fn reports_connection_separately_from_access() {
        let mut grant = grant();
        assert!(grant.description(999).contains("1 min"));
        grant.desktop = "ready".into();
        assert!(!grant.description(100).contains("can see"));
        grant.desktop = "connected".into();
        assert!(grant.description(100).contains("can see"));
        grant.desktop = "disconnected".into();
        assert!(grant.description(100).contains("disconnected"));
        grant.expires = 100 + 27 * 3600;
        assert!(grant.description(100).contains("1 d 3 h"));
        grant.expires = 100 + 30 * 86400;
        assert!(grant.description(100).contains("30 days"));
        assert_eq!(grant.file_message(), "");
    }
}
