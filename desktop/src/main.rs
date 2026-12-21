#![cfg_attr(windows, windows_subsystem = "windows")]

mod client;
mod diagnostics;
mod invitation;
mod uninstall;
mod updates;

use libui::EventQueueWithData;
use libui::controls::{
    Button, Control, Group, HorizontalBox, Label, MultilineEntry, Spinbox, TabGroup, VerticalBox,
};
use libui::prelude::*;
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::thread;
use std::time::{Duration, Instant};

const INSTALLED_TITLE: &str = "Request help from Dovie";

#[cfg(windows)]
fn existing_window(notification: bool) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let title: Vec<_> = INSTALLED_TITLE.encode_utf16().chain([0]).collect();
    // SAFETY: both arguments are NUL-terminated UTF-16 strings. The returned
    // HWND is borrowed. This never sends support data to another window.
    unsafe {
        let hwnd = FindWindowW(windows_sys::core::w!("libui_uiWindowClass"), title.as_ptr());
        if hwnd.is_null() || IsWindowVisible(hwnd) == 0 {
            return false;
        }
        if notification {
            // The visible window already polls for requests. Draw attention
            // to it without stealing keyboard focus or opening another copy.
            FlashWindowEx(&FLASHWINFO {
                cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
                hwnd,
                dwFlags: FLASHW_TRAY,
                uCount: 4,
                dwTimeout: 0,
            });
        } else {
            if IsIconic(hwnd) != 0 {
                ShowWindowAsync(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd);
        }
        true
    }
}

fn notify_desktop(gui: &std::path::Path) -> bool {
    #[cfg(windows)]
    if existing_window(true) {
        return true;
    }
    std::process::Command::new(gui).spawn().is_ok()
}

// libui moves child windows when a prompt is replaced. On Win32, parts of the
// previous question can remain painted on top of the next set of controls.
fn redraw_after_layout(_window: &Window) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Graphics::Gdi::*;
        // SAFETY: called on the UI thread with a live libui window. Win32
        // borrows its HWND and schedules a paint after layout has settled.
        unsafe {
            let hwnd = libui_ffi::uiControlHandle(_window.ptr().cast())
                as windows_sys::Win32::Foundation::HWND;
            if !hwnd.is_null() {
                RedrawWindow(
                    hwnd,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
                );
            }
        }
    }
}

enum Action {
    Enroll(std::path::PathBuf),
    Ask(String),
    Start(i64),
    Allow(u16),
    End(String),
    Files(String, String, &'static str),
    Dismiss(client::Dismiss),
    Update,
    Uninstall(uninstall::Plan, bool),
}

struct WorkerOutput {
    ui: UI,
    support: SupportControls,
    feedback: Label,
    last_error: Label,
    uninstall_notice: Label,
    confirm: Button,
    leave_link: Button,
    cancel: Button,
    uninstalling: Rc<Cell<bool>>,
    plan: Rc<RefCell<Option<uninstall::Plan>>>,
}

fn action(action: Action) -> client::Result<String> {
    if client::uninstall_pending() {
        return Err("Uninstall is in progress".into());
    }
    if let Action::Enroll(path) = action {
        client::enroll(&path)?;
        return Ok("Setup complete.".into());
    }
    if let Action::Update = action {
        return updates::check();
    }
    let bound = client::load()?;
    match action {
        Action::Ask(note) => {
            if !(1..=400).contains(&note.trim().chars().count()) {
                return Ok("Describe the issue using 1 to 400 characters.".into());
            }
            let sent: serde_json::Value = bound
                .post("request", json!({"note":note}))?
                .body_mut()
                .read_json()?;
            if sent["duplicate"] == true {
                return Ok("A request is already waiting. Your first note was kept.".into());
            }
            Ok(format!("Request #{} sent.", sent["id"]))
        }
        Action::Start(request) => {
            let grant = bound.grant(json!({"mode":"attended", "request":request}))?;
            if let Err(error) = client::start(&grant) {
                let _ = bound.finish(&grant.id);
                return Err(error);
            }
            Ok("Starting remote help. Approve control when your computer asks.".into())
        }
        Action::Allow(hours) => {
            let grant = bound.grant(json!({"mode":"timed", "hours":hours}))?;
            if let Err(error) = client::start(&grant) {
                let _ = bound.finish(&grant.id);
                return Err(error);
            }
            Ok(format!("Timed access approved for {hours} hours."))
        }
        Action::End(id) => {
            bound.finish(&id)?;
            Ok("Remote access ended.".into())
        }
        Action::Files(id, prompt, action) => {
            bound.files(&id, &prompt, action)?;
            Ok(match action {
                "approve" => "Approve the separate file prompt when it appears.",
                "decline" => "File request declined.",
                _ => "File access is ending.",
            }
            .into())
        }
        Action::Dismiss(client::Dismiss::Decline(id)) => {
            bound.send("decline", json!({"request": id}))?;
            Ok("Request declined.".into())
        }
        Action::Dismiss(client::Dismiss::Cancel(id)) => {
            bound.send("request", json!({"cancel": id}))?;
            Ok("Request cancelled.".into())
        }
        _ => unreachable!(),
    }
}

struct SupportStatus {
    message: String,
    enrolled: bool,
    online: bool,
    ready: Option<i64>,
    active: bool,
    grant: Option<client::Grant>,
    dismiss: Option<client::Dismiss>,
    problem: Option<String>,
}

fn status() -> SupportStatus {
    let mut status = SupportStatus {
        message: "Import the setup profile Dovie gave you.".into(),
        enrolled: false,
        online: false,
        ready: None,
        active: false,
        grant: None,
        dismiss: None,
        problem: None,
    };
    let bound = match client::load() {
        Ok(bound) => bound,
        Err(error)
            if matches!(
                error.downcast_ref::<keyring::Error>(),
                Some(keyring::Error::NoEntry)
            ) =>
        {
            return status;
        }
        Err(error) => {
            status.message = "Could not read the saved setup profile.".into();
            status.problem = Some(error.to_string());
            return status;
        }
    };
    status.enrolled = true;
    let state = match bound.state() {
        Ok(state) => state,
        Err(error) => {
            status.message = if matches!(
                error.downcast_ref::<ureq::Error>(),
                Some(ureq::Error::StatusCode(401))
            ) {
                "This computer is no longer paired. Ask Dovie for a new invitation.".into()
            } else {
                "Can't reach the support server. Retrying…".into()
            };
            status.problem = Some(error.to_string());
            return status;
        }
    };
    if state.preparing {
        status.message = "Access ended. Preparing the next session…".into();
        return status;
    }
    status.online = true;
    status.active = state.grant.is_some();
    status.ready = state.ready_request();
    status.dismiss = state.dismiss_request();
    status.grant = state.grant;
    status.message = if let Some(grant) = &status.grant {
        grant.description(state.server_time)
    } else if let Some(id) = status.ready {
        format!("Dovie is ready for request #{id}. You can allow screen control for 30 minutes.")
    } else if let Some(pending) = state.requests.first() {
        let remaining = pending
            .expires
            .saturating_sub(state.server_time)
            .div_ceil(60);
        format!(
            "Waiting for Dovie to answer request #{}. Expires in {remaining} min.",
            pending.id
        )
    } else if let Ok(message) =
        client::data_path().and_then(|root| Ok(std::fs::read_to_string(root.join("agent-error"))?))
    {
        message
    } else if let Some(recent) = state.recent {
        match recent.status.as_str() {
            "declined" => "Request declined. Remote access is off.".into(),
            "cancelled" => "Request cancelled. Remote access is off.".into(),
            "pending" | "accepted" if recent.expires <= state.server_time => {
                "Request expired. Send another when you're ready.".into()
            }
            _ => "Remote access is off.".into(),
        }
    } else {
        "Remote access is off.".into()
    };
    status
}

struct SupportControls {
    window: Window,
    status: Label,
    setup: Button,
    note: MultilineEntry,
    request: Button,
    start: Button,
    ready: Rc<Cell<Option<i64>>>,
    stop: Button,
    hours: Spinbox,
    allow: Button,
    file_label: Label,
    file_row: HorizontalBox,
    file_buttons: [Button; 3],
    dismiss_button: Button,
    displayed: Rc<RefCell<Option<client::Grant>>>,
    dismiss: Rc<Cell<Option<client::Dismiss>>>,
}

impl SupportControls {
    fn refresh(&mut self, ui: &mut UI, state: SupportStatus, feedback: &mut Label) {
        let changed = self.ready.get() != state.ready
            || self.dismiss.get() != state.dismiss
            || self
                .displayed
                .borrow()
                .as_ref()
                .map(|g| (&g.desktop, &g.files))
                != state.grant.as_ref().map(|g| (&g.desktop, &g.files));
        self.status.set_text(&state.message);
        self.ready.set(state.ready);
        if state.enrolled {
            self.setup.hide();
        } else {
            self.setup.show();
        }
        let can_request = state.online && !state.active && state.dismiss.is_none();
        ui.set_enabled(self.note.clone(), can_request);
        ui.set_enabled(self.request.clone(), can_request);
        ui.set_enabled(
            self.start.clone(),
            state.online && state.ready.is_some() && !state.active,
        );
        if state.online || state.problem.is_none() {
            *self.displayed.borrow_mut() = state.grant.clone();
        }
        self.dismiss.set(state.dismiss);
        if let Some(choice) = state.dismiss.filter(|_| !state.active) {
            self.dismiss_button.set_text(match choice {
                client::Dismiss::Decline(_) => "Decline",
                client::Dismiss::Cancel(_) => "Cancel my request",
            });
            self.dismiss_button.show();
        } else {
            self.dismiss_button.hide();
        }
        ui.set_enabled(
            self.stop.clone(),
            state.active || (state.enrolled && !state.online && self.displayed.borrow().is_some()),
        );
        let scope = state
            .grant
            .as_ref()
            .map(|g| g.files.as_str())
            .unwrap_or("off");
        if scope != "off" && !scope.is_empty() {
            self.file_label
                .set_text(state.grant.as_ref().unwrap().file_message());
            self.file_label.show();
        } else {
            self.file_label.hide();
        }
        for (index, button) in self.file_buttons.iter_mut().enumerate() {
            if (index < 2 && scope == "requested")
                || (index == 2 && matches!(scope, "approved" | "opening" | "connected"))
            {
                button.show();
            } else {
                button.hide();
            }
        }
        if matches!(scope, "requested" | "approved" | "opening" | "connected") {
            self.file_row.show();
        } else {
            self.file_row.hide();
        }
        ui.set_enabled(self.hours.clone(), state.online && !state.active);
        ui.set_enabled(self.allow.clone(), state.online && !state.active);
        if changed {
            // Remove instructions for the previous connection or consent prompt.
            feedback.set_text("");
            redraw_after_layout(&self.window);
        }
    }
}

fn worker(
    actions: Receiver<Action>,
    updates: EventQueueWithData<RefCell<WorkerOutput>>,
    check_update: bool,
) {
    if check_update && let Err(error) = crate::updates::check() {
        diagnostics::record("Automatic update check", &error.to_string());
    }
    let mut last_poll_error = None;
    let mut next = Instant::now();
    loop {
        match actions.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Ok(Action::Uninstall(plan, keep_link)) => {
                let outcome = plan.remove(keep_link).map_err(|error| error.to_string());
                if let Err(error) = &outcome {
                    diagnostics::record("Uninstall Request Help", error);
                }
                let finished = outcome.is_ok();
                updates.queue_main(move |output| {
                    let mut output = output.borrow_mut();
                    match outcome {
                        Ok(true) => output.ui.quit(),
                        Ok(false) => {
                            output.uninstall_notice.set_text(
                                "Local access has ended. The server did not confirm revocation.",
                            );
                            output.cancel.set_text("Close");
                            output.cancel.enable();
                        }
                        Err(error) => {
                            output
                                .uninstall_notice
                                .set_text(&format!("Uninstall incomplete. {error}"));
                            output.confirm.enable();
                            if plan.can_leave_link() {
                                output.leave_link.enable();
                            }
                            *output.plan.borrow_mut() = Some(plan);
                            output.cancel.enable();
                            output.uninstalling.set(false);
                        }
                    }
                });
                if finished {
                    return;
                }
                next = Instant::now() + Duration::from_secs(15);
            }
            Ok(item) => {
                let operation = match &item {
                    Action::Enroll(_) => "Import setup profile",
                    Action::Ask(_) => "Send help request",
                    Action::Start(_) => "Start remote help",
                    Action::Allow(_) => "Allow timed access",
                    Action::End(_) => "End remote access",
                    Action::Files(..) => "File management",
                    Action::Dismiss(client::Dismiss::Decline(_)) => "Decline connection",
                    Action::Dismiss(client::Dismiss::Cancel(_)) => "Cancel request",
                    Action::Update => "Check for updates",
                    Action::Uninstall(..) => unreachable!(),
                };
                match action(item) {
                    Ok(message) => updates.queue_main(move |out| {
                        let mut out = out.borrow_mut();
                        out.last_error.set_text("");
                        out.feedback.set_text(&message);
                    }),
                    Err(error) => {
                        diagnostics::record(operation, &error.to_string());
                        updates.queue_main(move |out| {
                            out.borrow_mut().last_error.set_text(&format!(
                                "{operation} failed. See Diagnostics for details."
                            ));
                        });
                    }
                }
                next = Instant::now();
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                let message = status();
                let interval = if message.active || message.ready.is_some() {
                    3
                } else {
                    10
                };
                if message.problem != last_poll_error {
                    if let Some(error) = &message.problem {
                        diagnostics::record("Check support status", error);
                    }
                    last_poll_error = message.problem.clone();
                }
                updates.queue_main(move |output| {
                    let mut output = output.borrow_mut();
                    let WorkerOutput {
                        ui,
                        support,
                        feedback,
                        ..
                    } = &mut *output;
                    support.refresh(ui, message, feedback);
                });
                next = Instant::now() + Duration::from_secs(interval);
            }
            Err(_) => break,
        }
    }
}

fn send(sender: &SyncSender<Action>, action: Action) {
    if let Err(TrySendError::Full(_)) = sender.try_send(action) {
        // A network operation is already queued.
    }
}

fn watch() -> client::Result<()> {
    if client::uninstall_pending() {
        return Ok(());
    }
    let root = client::data_directory()?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join("watch.lock"))?;
    fs2::FileExt::try_lock_exclusive(&lock)?;
    if client::uninstall_pending() {
        return Ok(());
    }
    let marker = root.join("last-outgoing");
    let gui = match std::env::args_os().nth(2) {
        Some(path) => std::path::PathBuf::from(path),
        None => std::env::current_exe()?,
    };
    let mut seen = std::fs::read_to_string(&marker).unwrap_or_default();
    while !client::uninstall_pending() {
        if let Ok(client) = client::load()
            && let Ok(state) = client.state()
            && let Some(key) = state.notification()
            && key != seen
            && !client::uninstall_pending()
            && notify_desktop(&gui)
        {
            seen = key;
            std::fs::write(&marker, &seen)?;
        }
        for _ in 0..20 {
            if client::uninstall_pending() {
                break;
            }
            thread::sleep(Duration::from_secs(1));
        }
    }
    Ok(())
}

fn main() {
    let uninstall_only = std::env::args().nth(1).as_deref() == Some("--uninstall");
    match std::env::args().nth(1).as_deref() {
        #[cfg(windows)]
        Some("--prepare-install") => {
            let directory = std::env::args_os().nth(2);
            let status = directory
                .filter(|path| std::path::Path::new(path).is_absolute())
                .and_then(|path| {
                    uninstall::powershell(include_str!("../packaging/prepare-windows-install.ps1"))
                        .ok()?
                        .env("REQUEST_HELP_INSTALL_DIR", path)
                        .status()
                        .ok()
                });
            std::process::exit(status.and_then(|status| status.code()).unwrap_or(1));
        }
        Some("--supervise") => {
            let Some(id) = std::env::args().nth(2) else {
                return;
            };
            let Some(mode) = std::env::args().nth(3) else {
                return;
            };
            if !matches!(mode.as_str(), "timed" | "attended") {
                return;
            }
            if let Err(error) = client::supervise(&id, &mode) {
                eprintln!("{error}");
                if client::uninstall_pending() {
                    return;
                }
                diagnostics::record("MeshAgent supervisor", &error.to_string());
                if let Ok(root) = client::data_path() {
                    let _ = std::fs::write(
                        root.join("agent-error"),
                        "MeshAgent could not start. The agent may be unavailable or blocked by this device's policy.",
                    );
                }
                if let Ok(client) = client::load() {
                    let _ = client.finish(&id);
                }
            }
            return;
        }
        Some("--watch") => {
            if let Err(error) = watch() {
                diagnostics::record("Notification helper", &error.to_string());
            }
            return;
        }
        Some("--apply-update") => {
            if option_env!("REQUEST_HELP_UPDATE_KEY").is_none() {
                return;
            }
            if let Err(error) = updates::apply() {
                diagnostics::record("Apply update", &error.to_string());
            }
            return;
        }
        _ => {}
    }
    if !uninstall_only && invitation::launch_if_invited() {
        return;
    }
    #[cfg(windows)]
    if !uninstall_only && existing_window(false) {
        return;
    }
    let ui = UI::init().expect("A graphical desktop is required");
    let displayed: Rc<RefCell<Option<client::Grant>>> = Rc::new(RefCell::new(None));
    let dismiss = Rc::new(Cell::new(None));
    let window = Rc::new(RefCell::new(Window::new(
        &ui,
        INSTALLED_TITLE,
        610,
        470,
        WindowType::NoMenubar,
    )));
    window.borrow_mut().set_margined(true);
    let uninstalling = Rc::new(Cell::new(false));
    let close_ui = ui.clone();
    let busy = uninstalling.clone();
    let closing_session = displayed.clone();
    window.borrow_mut().on_closing(&ui, move |_| {
        if !busy.get() {
            if let Some(grant) = closing_session
                .borrow()
                .as_ref()
                .filter(|g| g.mode == "attended")
            {
                let _ = client::stop_local(&grant.id);
            }
            close_ui.quit();
        }
    });
    let (sender, actions) = sync_channel(4);

    let mut panel = VerticalBox::new();
    panel.set_padded(true);
    let mut session = VerticalBox::new();
    session.set_padded(true);
    let label = Label::new("Checking support status…");
    session.append(label.clone(), LayoutStrategy::Compact);

    let mut setup = Button::new("Import setup profile…");
    let picker = Rc::clone(&window);
    let setup_sender = sender.clone();
    setup.on_clicked(move |_| {
        if let Some(path) = picker.borrow().open_file() {
            send(&setup_sender, Action::Enroll(path));
        }
    });
    setup.hide();
    session.append(setup.clone(), LayoutStrategy::Compact);

    let mut session_actions = HorizontalBox::new();
    session_actions.set_padded(true);
    let mut start = Button::new("Start remote help");
    let start_sender = sender.clone();
    let ready = Rc::new(Cell::new(None));
    let request_id = ready.clone();
    start.on_clicked(move |button| {
        if let Some(id) = request_id.get() {
            button.disable();
            send(&start_sender, Action::Start(id));
        }
    });
    start.disable();
    session_actions.append(start.clone(), LayoutStrategy::Stretchy);
    let mut stop = Button::new("End remote access");
    let stop_sender = sender.clone();
    let stop_session = displayed.clone();
    stop.on_clicked(move |_| {
        let id = stop_session
            .borrow()
            .as_ref()
            .map(|g| g.id.clone())
            .or_else(client::current_grant);
        if let Some(id) = id {
            let _ = client::stop_local(&id);
            send(&stop_sender, Action::End(id));
        }
    });
    stop.disable();
    session_actions.append(stop.clone(), LayoutStrategy::Stretchy);
    let mut dismiss_button = Button::new("Decline");
    let dismiss_sender = sender.clone();
    let choice = dismiss.clone();
    dismiss_button.on_clicked(move |_| {
        if let Some(action) = choice.get() {
            send(&dismiss_sender, Action::Dismiss(action));
        }
    });
    dismiss_button.hide();
    session_actions.append(dismiss_button.clone(), LayoutStrategy::Stretchy);
    session.append(session_actions, LayoutStrategy::Compact);
    let mut file_label = Label::new("");
    file_label.hide();
    session.append(file_label.clone(), LayoutStrategy::Compact);
    let mut files = HorizontalBox::new();
    files.set_padded(true);
    let mut file_buttons = [
        Button::new("Allow file management"),
        Button::new("Decline files"),
        Button::new("End file access"),
    ];
    for (button, action) in file_buttons.iter_mut().zip(["approve", "decline", "stop"]) {
        let current = displayed.clone();
        let tx = sender.clone();
        button.on_clicked(move |_| {
            if let Some(grant) = current.borrow().as_ref()
                && let Some(prompt) = &grant.files_id
            {
                send(&tx, Action::Files(grant.id.clone(), prompt.clone(), action));
            }
        });
        button.hide();
        files.append(button.clone(), LayoutStrategy::Stretchy);
    }
    files.hide();
    session.append(files.clone(), LayoutStrategy::Compact);
    panel.append(group("Remote access", session), LayoutStrategy::Compact);

    let mut pages = TabGroup::new();
    let mut request_page = VerticalBox::new();
    request_page.set_padded(true);
    request_page.append(
        Label::new("What do you need help with?"),
        LayoutStrategy::Compact,
    );
    let mut note = MultilineEntry::new();
    note.disable();
    request_page.append(note.clone(), LayoutStrategy::Stretchy);
    let mut request = Button::new("Send help request");
    let request_sender = sender.clone();
    let note_input = note.clone();
    request.on_clicked(move |_| send(&request_sender, Action::Ask(note_input.value())));
    request.disable();
    request_page.append(request.clone(), LayoutStrategy::Compact);
    let request_index = pages.append("Request help", request_page);
    pages.set_margined(request_index - 1, true);

    let mut timed_page = VerticalBox::new();
    timed_page.set_padded(true);
    for text in [
        "Dovie can control your screen without asking during this time.",
        "You’ll still be asked before Dovie opens the separate file manager.",
        "Closing this window leaves timed access on. Use End remote access to stop.",
    ] {
        timed_page.append(Label::new(text), LayoutStrategy::Compact);
    }
    let mut duration = HorizontalBox::new();
    duration.set_padded(true);
    duration.append(Label::new("Duration in hours"), LayoutStrategy::Compact);
    let mut hours = Spinbox::new(1, 720);
    hours.disable();
    duration.append(hours.clone(), LayoutStrategy::Compact);
    timed_page.append(duration, LayoutStrategy::Compact);
    let mut allow = Button::new("Allow timed access");
    let allow_sender = sender.clone();
    let input = hours.clone();
    allow.on_clicked(move |_| send(&allow_sender, Action::Allow(input.value() as u16)));
    allow.disable();
    timed_page.append(allow.clone(), LayoutStrategy::Compact);
    let timed_index = pages.append("Timed access", timed_page);
    pages.set_margined(timed_index - 1, true);

    let feedback = Label::new("");
    let mut settings = VerticalBox::new();
    settings.set_padded(true);
    let mut check = Button::new(if option_env!("REQUEST_HELP_UPDATE_KEY").is_some() {
        "Check for updates"
    } else {
        "How to update Request Help"
    });
    let update_sender = sender.clone();
    check.on_clicked(move |_| send(&update_sender, Action::Update));
    settings.append(check, LayoutStrategy::Compact);
    let mut about = Button::new("About");
    let mut about_window = details_window(&ui, "About Request Help");
    let (mut details, mut about_panel) = details_panel();
    details.set_value(&format!(
        "Request help from Dovie · version {}\n\nSend a support request and decide when remote access starts and ends.\n\nRequest Help app\n{}\n\nBackground notification helper\n{}\n\nMeshAgent\n{}\n\nSaved device credential\n{}\n\nDesktop and app menu shortcuts\n{}\n\nLocal app data\n{}\n\nGitHub source and setup instructions\n{}",
        env!("CARGO_PKG_VERSION"), uninstall::APP, uninstall::WATCHER, uninstall::AGENT,
        uninstall::CREDENTIAL, uninstall::SHORTCUTS, uninstall::DATA, uninstall::GITHUB,
    ));
    let mut github = Button::new("Open GitHub");
    let github_window = about_window.clone();
    github.on_clicked(move |_| {
        if let Err(error) = uninstall::open_github() {
            github_window.modal_err("Could not open GitHub", &error.to_string());
        }
    });
    let mut about_buttons = HorizontalBox::new();
    about_buttons.set_padded(true);
    let mut close_about = Button::new("Close");
    let mut close_window = about_window.clone();
    close_about.on_clicked(move |_| close_window.hide());
    about_buttons.append(github, LayoutStrategy::Compact);
    about_buttons.append(close_about, LayoutStrategy::Compact);
    about_panel.append(about_buttons, LayoutStrategy::Compact);
    about_window.set_child(about_panel);
    about.on_clicked(move |_| about_window.show());
    settings.append(about, LayoutStrategy::Compact);

    let mut uninstall_window = details_window(&ui, "Uninstall Request Help");
    let (mut inventory, mut uninstall_panel) = details_panel();
    let mut notice = Label::new("");
    uninstall_panel.append(notice.clone(), LayoutStrategy::Compact);
    let mut buttons = HorizontalBox::new();
    buttons.set_padded(true);
    let confirm = Button::new("Uninstall everything");
    let leave_link = Button::new("Uninstall and leave reinstall link");
    let mut cancel = Button::new("Cancel");
    let plan = Rc::new(RefCell::new(None));
    let close_ui = ui.clone();
    let mut close_window = uninstall_window.clone();
    let busy = uninstalling.clone();
    cancel.on_clicked(move |button| {
        if uninstall_only || button.text() == "Close" {
            close_ui.quit();
        } else if !busy.get() {
            close_window.hide();
        }
    });
    let close_ui = ui.clone();
    let busy = uninstalling.clone();
    uninstall_window.on_closing(&ui, move |window| {
        if !busy.get() {
            if uninstall_only {
                close_ui.quit();
            } else {
                window.hide();
            }
        }
    });
    for (mut choice, keep_link) in [(confirm.clone(), false), (leave_link.clone(), true)] {
        let mut cancel = cancel.clone();
        let mut confirm = confirm.clone();
        let mut leave_link = leave_link.clone();
        let mut progress = notice.clone();
        let busy = uninstalling.clone();
        let approved_plan = plan.clone();
        let sender = sender.clone();
        choice.on_clicked(move |_| {
            if busy.get() {
                return;
            }
            let Some(next) = approved_plan.borrow_mut().take() else {
                return;
            };
            match sender.try_send(Action::Uninstall(next, keep_link)) {
                Ok(()) => {
                    busy.set(true);
                    confirm.disable();
                    leave_link.disable();
                    cancel.disable();
                    progress.set_text("Ending remote access and removing Request Help…");
                }
                Err(TrySendError::Full(Action::Uninstall(next, _))) => {
                    *approved_plan.borrow_mut() = Some(next);
                    progress.set_text("Request Help is busy. Try again in a moment.");
                }
                Err(_) => progress.set_text("Close Request Help and try again."),
            }
        });
    }
    buttons.append(cancel.clone(), LayoutStrategy::Compact);
    buttons.append(confirm.clone(), LayoutStrategy::Compact);
    buttons.append(leave_link.clone(), LayoutStrategy::Compact);
    uninstall_panel.append(buttons, LayoutStrategy::Compact);
    uninstall_window.set_child(uninstall_panel);
    let notice_for_worker = notice.clone();
    let plan_for_worker = plan.clone();
    let busy = uninstalling.clone();
    let mut show_confirm = confirm.clone();
    let mut show_leave_link = leave_link.clone();
    let mut open_uninstall = move || {
        if busy.get() {
            return;
        }
        match uninstall::Plan::current() {
            Ok(next) => {
                inventory.set_value(&next.description());
                show_confirm.enable();
                if next.can_leave_link() {
                    show_leave_link.enable();
                } else {
                    show_leave_link.disable();
                }
                *plan.borrow_mut() = Some(next);
            }
            Err(error) => {
                inventory.set_value(&format!("Could not inspect this installation. {error}"));
                *plan.borrow_mut() = None;
                show_confirm.disable();
                show_leave_link.disable();
            }
        }
        notice.set_text("");
        uninstall_window.show();
    };
    let last_error = Label::new("");
    let output = EventQueueWithData::new(
        &ui,
        RefCell::new(WorkerOutput {
            ui: ui.clone(),
            support: SupportControls {
                window: window.borrow().clone(),
                status: label,
                setup,
                note,
                request,
                start,
                ready,
                stop,
                hours,
                allow,
                file_label,
                file_row: files,
                file_buttons,
                dismiss_button,
                displayed,
                dismiss,
            },
            feedback: feedback.clone(),
            last_error: last_error.clone(),
            uninstall_notice: notice_for_worker,
            confirm,
            leave_link,
            cancel,
            uninstalling,
            plan: plan_for_worker,
        }),
    );
    thread::spawn(move || worker(actions, output, !uninstall_only));
    let mut uninstall = Button::new("Uninstall");
    if uninstall_only {
        open_uninstall();
    } else {
        uninstall.on_clicked(move |_| open_uninstall());
    }
    settings.append(uninstall, LayoutStrategy::Compact);
    let settings_index = pages.append("Settings", settings);
    pages.set_margined(settings_index - 1, true);
    panel.append(pages, LayoutStrategy::Stretchy);
    panel.append(feedback, LayoutStrategy::Compact);
    panel.append(last_error, LayoutStrategy::Compact);
    panel.append(diagnostics_button(&ui), LayoutStrategy::Compact);
    window.borrow_mut().set_child(panel);
    if !uninstall_only {
        window.borrow_mut().show();
    }
    ui.main();
}

fn diagnostics_button(ui: &UI) -> Button {
    let mut window = details_window(ui, "Request Help diagnostics");
    let (mut details, mut panel) = details_panel();
    let mut buttons = HorizontalBox::new();
    buttons.set_padded(true);
    let mut save = Button::new("Save error log…");
    let save_window = window.clone();
    save.on_clicked(move |_| {
        if let Some(path) = save_window.save_file() {
            let result = diagnostics::history().and_then(|log| {
                std::fs::write(
                    path,
                    format!(
                        "Request Help {} · {}\nTimestamps are Unix seconds (UTC).\n\n{log}",
                        env!("CARGO_PKG_VERSION"),
                        std::env::consts::OS
                    ),
                )?;
                Ok(())
            });
            if let Err(error) = result {
                save_window.modal_err("Could not save error log", &error.to_string());
            }
        }
    });
    buttons.append(save, LayoutStrategy::Compact);
    let mut close = Button::new("Close");
    let mut close_window = window.clone();
    close.on_clicked(move |_| close_window.hide());
    buttons.append(close, LayoutStrategy::Compact);
    panel.append(buttons, LayoutStrategy::Compact);
    window.set_child(panel);
    let mut open = Button::new("Diagnostics");
    open.on_clicked(move |_| {
        let log = match diagnostics::history() {
            Ok(log) if log.is_empty() => "No errors recorded yet.".to_string(),
            Ok(log) => log,
            Err(error) => format!("Could not read the error history. {error}"),
        };
        details.set_value(&log);
        window.show();
    });
    open
}

fn group(title: &str, content: impl Into<Control>) -> Group {
    let mut group = Group::new(title);
    group.set_margined(true);
    group.set_child(content);
    group
}

fn details_window(ui: &UI, title: &str) -> Window {
    let mut window = Window::new(ui, title, 540, 440, WindowType::NoMenubar);
    window.on_closing(ui, |window| window.hide());
    window
}

fn details_panel() -> (MultilineEntry, VerticalBox) {
    let mut panel = VerticalBox::new();
    panel.set_padded(true);
    let mut details = MultilineEntry::new();
    details.set_readonly(true);
    panel.append(details.clone(), LayoutStrategy::Stretchy);
    (details, panel)
}
