use crate::client::{self, Result};
use directories::{BaseDirs, UserDirs};
use serde_json::json;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

const RELEASES: &str = "https://github.com/DovieW/request-help/releases";
pub const GITHUB: &str = "https://github.com/DovieW/request-help";
pub const APP: &str = "Opens the support interface and checks GitHub for app updates.";
pub const WATCHER: &str = "Checks for help requests from Dovie after you sign in.";
pub const AGENT: &str = "Carries screen sharing and control during an approved access window.";
pub const CREDENTIAL: &str = "Identifies this computer to the support service.";
pub const SHORTCUTS: &str = "Open Request Help from your desktop or app menu.";
pub const DATA: &str = "Stores support status, temporary agent downloads, and app updates.";

struct Item {
    name: &'static str,
    purpose: &'static str,
    files: Vec<PathBuf>,
}

impl Item {
    fn new(name: &'static str, purpose: &'static str, files: Vec<PathBuf>) -> Self {
        Self {
            name,
            purpose,
            files: files
                .into_iter()
                .filter(|path| path.symlink_metadata().is_ok())
                .collect(),
        }
    }
}

pub struct Plan {
    items: Vec<Item>,
    data: PathBuf,
    credential: Option<bool>,
    reinstall: Option<PathBuf>,
    #[cfg(windows)]
    install_dir: PathBuf,
}

impl Plan {
    pub fn current() -> Result<Self> {
        let base = BaseDirs::new().ok_or("Could not locate your home folder")?;
        let desktop = UserDirs::new().and_then(|dirs| {
            dirs.desktop_dir()
                .filter(|path| *path != base.home_dir())
                .map(Path::to_owned)
        });
        let current = std::env::current_exe()?;
        let data = client::data_path()?;
        #[cfg(target_os = "linux")]
        let (app, mut shortcuts, helper) = {
            let installed = base.home_dir().join(".local/bin/request-help");
            let mut app = vec![current];
            if !app.contains(&installed) {
                app.push(installed);
            }
            (
                app,
                vec![base.data_dir().join("applications/request-help.desktop")],
                vec![
                    base.config_dir()
                        .join("autostart/request-help-watch.desktop"),
                ],
            )
        };
        #[cfg(target_os = "macos")]
        let (app, mut shortcuts, helper) = {
            let installed = base.home_dir().join("Applications/Request Help.app");
            let current_bundle = current.ancestors().find(|path| {
                current.strip_prefix(path).ok() == Some(Path::new("Contents/MacOS/request-help"))
                    && is_our_bundle(path)
            });
            let mut app = vec![current_bundle.map_or(current.clone(), Path::to_owned)];
            if is_our_bundle(&installed) && !app.contains(&installed) {
                app.push(installed);
            }
            (
                app,
                Vec::new(),
                vec![
                    base.home_dir()
                        .join("Library/LaunchAgents/dev.doview.request-help.watch.plist"),
                ],
            )
        };
        #[cfg(windows)]
        let (app, mut shortcuts, helper, install_dir) = {
            let install_dir = base.data_local_dir().join("Request Help");
            let programs = base
                .config_dir()
                .join("Microsoft/Windows/Start Menu/Programs");
            let mut app = vec![current];
            for filename in ["request-help.exe", "Uninstall.exe"] {
                let path = install_dir.join(filename);
                if !app.contains(&path) {
                    app.push(path);
                }
            }
            (
                app,
                vec![programs.join("Request help from Dovie.lnk")],
                vec![
                    programs.join("Startup/Request help notifications.lnk"),
                    install_dir.join("request-watch.exe"),
                ],
                install_dir,
            )
        };
        let reinstall = desktop.as_ref().filter(|path| path.is_dir()).map(|path| {
            #[cfg(target_os = "linux")]
            let name = "Reinstall Request Help.desktop";
            #[cfg(target_os = "macos")]
            let name = "Reinstall Request Help.webloc";
            #[cfg(windows)]
            let name = "Reinstall Request Help.url";
            path.join(name)
        });
        if let Some(desktop) = desktop {
            #[cfg(target_os = "linux")]
            let filename = "request-help.desktop";
            #[cfg(target_os = "macos")]
            let filename = "Request Help.app";
            #[cfg(windows)]
            let filename = "Request help from Dovie.lnk";
            let link = desktop.join(filename);
            #[cfg(target_os = "macos")]
            if fs::read_link(&link).ok()
                == Some(base.home_dir().join("Applications/Request Help.app"))
            {
                shortcuts.push(link);
            }
            #[cfg(not(target_os = "macos"))]
            shortcuts.push(link);
        }
        Ok(Self {
            items: vec![
                Item::new("Request Help app", APP, app),
                Item::new("Desktop and app menu shortcuts", SHORTCUTS, shortcuts),
                Item::new("Background notification helper", WATCHER, helper),
                Item::new(
                    "MeshAgent and its configuration",
                    AGENT,
                    vec![data.join("agent-runtime")],
                ),
                Item::new("Local app data", DATA, vec![data.clone()]),
            ],
            data,
            credential: client::credential_present().ok(),
            reinstall,
            #[cfg(windows)]
            install_dir,
        })
    }

    pub fn description(&self) -> String {
        let mut text =
            String::from("Both options end remote access and remove the items listed below.\n\n");
        text.push_str("Uninstall everything removes the app and its files. Uninstall and leave reinstall link does the same and leaves a desktop link to GitHub Releases. Reinstalling needs a new setup profile.\n\n");
        for item in &self.items {
            if item.files.is_empty() {
                continue;
            }
            text.push_str(&format!("{}\n{}\n", item.name, item.purpose));
            for path in &item.files {
                text.push_str(&format!("{}\n", path.display()));
            }
            text.push('\n');
        }
        match self.credential {
            Some(true) => text.push_str(&format!("Device credential in your system keyring\n{CREDENTIAL}\n\n")),
            None => text.push_str("Device credential\nThe system keyring could not be checked. Uninstall will attempt to clear the credential.\n\n"),
            Some(false) => {}
        }
        #[cfg(windows)]
        if self.install_dir.join("Uninstall.exe").is_file() {
            text.push_str(
                "Windows Installed apps entry\nLets Windows list and uninstall Request Help.\n\n",
            );
        }
        if self.reinstall.as_deref().is_some_and(is_reinstall_link) {
            text.push_str(
                "Existing reinstall link\nUninstall everything also removes this desktop link.\n\n",
            );
        }
        text.push_str("This removes the MeshAgent downloaded by Request Help. A separately installed MeshCentral agent has its own uninstaller.");
        text
    }

    pub fn can_leave_link(&self) -> bool {
        self.reinstall.is_some()
    }

    pub fn remove(&self, leave_link: bool) -> Result<bool> {
        let data = client::data_directory()?;
        let marker = data.join("uninstalling");
        fs::write(&marker, "")?;
        let outcome = self.remove_marked(leave_link);
        if outcome.is_err() {
            let _ = fs::remove_file(&marker);
        }
        outcome
    }

    fn remove_marked(&self, leave_link: bool) -> Result<bool> {
        if leave_link {
            let link = self
                .reinstall
                .as_deref()
                .ok_or("Could not locate the desktop folder")?;
            if !is_reinstall_link(link) {
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(link)
                    .map_err(|error| {
                        format!("Could not create the desktop reinstall link: {error}")
                    })?;
                if let Err(error) = file.write_all(reinstall_contents().as_bytes()) {
                    let _ = fs::remove_file(link);
                    return Err(error.into());
                }
            }
        }

        self.stop_legacy_watcher()?;
        let _watcher = wait_for_lock(&self.data.join("watch.lock"))?;
        let _agent = wait_for_lock(&self.data.join("agent.lock"))?;
        let revoked = match client::load() {
            Ok(bound) => bound.send("end", json!({})).is_ok(),
            Err(_) => self.credential == Some(false),
        };
        client::delete_credential()?;
        if !leave_link
            && let Some(link) = self
                .reinstall
                .as_deref()
                .filter(|link| is_reinstall_link(link))
        {
            remove_path(link, false)?;
        }
        // Windows holds open lock files until these handles close.
        drop((_watcher, _agent));

        #[cfg(not(windows))]
        for path in self
            .items
            .iter()
            .skip(1)
            .take(2)
            .flat_map(|item| &item.files)
        {
            remove_path(path, false)?;
        }
        // Even an app that was never enrolled creates the uninstall marker.
        remove_path(&self.data, true)?;
        #[cfg(windows)]
        self.remove_windows_files()?;
        #[cfg(not(windows))]
        for path in &self.items[0].files {
            #[cfg(target_os = "macos")]
            let is_bundle = is_our_bundle(path);
            #[cfg(target_os = "linux")]
            let is_bundle = false;
            remove_path(path, is_bundle)?;
        }
        Ok(revoked)
    }

    #[cfg(target_os = "linux")]
    fn stop_legacy_watcher(&self) -> Result<()> {
        use std::os::unix::ffi::OsStrExt;

        // Earlier versions keep a lock but do not check the uninstall marker.
        // Match the exact executable and watch argument, never by process name.
        for entry in fs::read_dir("/proc")?.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let Some(pid) = name.to_str().and_then(|name| name.parse::<u32>().ok()) else {
                continue;
            };
            let Ok(executable) = fs::read_link(path.join("exe")) else {
                continue;
            };
            let bytes = executable.as_os_str().as_bytes();
            // A pilot watcher can still hold the old binary after an upgrade.
            let installed_path =
                std::ffi::OsStr::from_bytes(bytes.strip_suffix(b" (deleted)").unwrap_or(bytes));
            if self.items[0]
                .files
                .iter()
                .any(|file| file.as_os_str() == installed_path)
                && fs::read(path.join("cmdline"))
                    .is_ok_and(|args| args.split(|&byte| byte == 0).nth(1) == Some(b"--watch"))
            {
                let _ = Command::new("/usr/bin/kill").arg(pid.to_string()).status();
            }
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn stop_legacy_watcher(&self) -> Result<()> {
        let uid = Command::new("/usr/bin/id").arg("-u").output()?;
        if !uid.status.success() {
            return Err("Could not identify the signed-in user".into());
        }
        let target = format!(
            "gui/{}/dev.doview.request-help.watch",
            std::str::from_utf8(&uid.stdout)?.trim()
        );
        // bootout also works when the login helper is from an older version.
        let _ = Command::new("/bin/launchctl")
            .args(["bootout", &target])
            .output()?;
        Ok(())
    }

    #[cfg(windows)]
    fn stop_legacy_watcher(&self) -> Result<()> {
        let status = powershell(
            "$ErrorActionPreference = 'Stop'; Get-Process -Name request-watch -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $env:REQUEST_HELP_WATCHER } | Stop-Process",
        )?
        .env("REQUEST_HELP_WATCHER", self.install_dir.join("request-watch.exe"))
        .status()?;
        if !status.success() {
            return Err("Could not stop the Request Help notification helper".into());
        }
        Ok(())
    }

    #[cfg(windows)]
    fn remove_windows_files(&self) -> Result<()> {
        let paths: Vec<_> = self
            .items
            .iter()
            .take(3)
            .flat_map(|item| &item.files)
            .collect();
        // An executable is locked until this app exits. The helper receives the
        // paths as data and never inserts them into a command string.
        powershell(include_str!("../packaging/remove-windows.ps1"))?
            .env("REQUEST_HELP_FILES", serde_json::to_string(&paths)?)
            .env("REQUEST_HELP_INSTALL_DIR", &self.install_dir)
            .env("REQUEST_HELP_PID", std::process::id().to_string())
            .spawn()?;
        Ok(())
    }
}

fn reinstall_contents() -> String {
    #[cfg(target_os = "linux")]
    return format!(
        "[Desktop Entry]\nType=Link\nName=Reinstall Request Help\nURL={RELEASES}\nIcon=web-browser\n"
    );
    #[cfg(target_os = "macos")]
    return format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict><key>URL</key><string>{RELEASES}</string></dict></plist>\n"
    );
    #[cfg(windows)]
    return format!("[InternetShortcut]\r\nURL={RELEASES}\r\n");
}

fn is_reinstall_link(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|meta| meta.is_file() && meta.len() < 1024)
        && fs::read_to_string(path).is_ok_and(|contents| contents == reinstall_contents())
}

#[cfg(target_os = "macos")]
fn is_our_bundle(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "app")
        && path
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_dir())
        && fs::read_to_string(path.join("Contents/Info.plist"))
            .is_ok_and(|plist| plist.contains("<string>dev.doview.request-help</string>"))
}

fn wait_for_lock(path: &Path) -> Result<fs::File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    let deadline = Instant::now() + Duration::from_secs(32);
    loop {
        match fs2::FileExt::try_lock_exclusive(&file) {
            Ok(()) => return Ok(file),
            Err(error) if error.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(200));
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                return Err(
                    "A Request Help background process is still running. Close it and retry."
                        .into(),
                );
            }
            Err(error) => return Err(error.into()),
        }
    }
}

fn remove_path(path: &Path, directory: bool) -> Result<()> {
    let result = match path.symlink_metadata() {
        Ok(metadata) if directory && metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) => Err(error),
    };
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("Could not remove {}: {error}", path.display()).into()),
    }
}

#[cfg(windows)]
pub(crate) fn powershell(script: &str) -> Result<Command> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::os::windows::process::CommandExt;
    let executable =
        PathBuf::from(std::env::var_os("SystemRoot").ok_or("Missing Windows system folder")?)
            .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let encoded = STANDARD.encode(
        script
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    );
    let mut command = Command::new(executable);
    command
        .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
        .creation_flags(0x08000000);
    Ok(command)
}

pub fn open_github() -> Result<()> {
    #[cfg(target_os = "linux")]
    let mut command = Command::new("xdg-open");
    #[cfg(target_os = "macos")]
    let mut command = Command::new("/usr/bin/open");
    #[cfg(windows)]
    let mut command = {
        let mut command = Command::new("rundll32.exe");
        command.arg("url.dll,FileProtocolHandler");
        command
    };
    command.arg(GITHUB).spawn()?;
    Ok(())
}
