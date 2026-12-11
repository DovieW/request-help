#![cfg_attr(windows, windows_subsystem = "windows")]

mod client;
mod diagnostics;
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

enum Action {
    Enroll(std::path::PathBuf),
    Ask(String),
    Start,
    Allow(u16),
    End,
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
            bound.send("request", json!({"note": note}))?;
            Ok("Request sent.".into())
        }
        Action::Start => {
            let state = bound.state()?;
            if state.grant.is_none() {
                let request = state
                    .requests
                    .iter()
                    .find(|request| {
                        (request.direction == "incoming" && request.status == "accepted")
                            || (request.direction == "outgoing" && request.status == "pending")
                    })
                    .ok_or("No accepted or incoming request")?;
                bound.send("grant", json!({"mode": "attended", "request": request.id}))?;
            }
            client::start()?;
            Ok("Starting remote help. Approve control when your computer asks.".into())
        }
        Action::Allow(hours) => {
            bound.send("grant", json!({"mode": "timed", "hours": hours}))?;
            client::start()?;
            Ok(format!(
                "Starting timed access for {hours} hours. Use End remote access to revoke it."
            ))
        }
        Action::End => {
            client::end()?;
            Ok("Remote access ended.".into())
        }
        _ => unreachable!(),
    }
}

struct SupportStatus {
    message: String,
    enrolled: bool,
    online: bool,
    ready: bool,
    active: bool,
    problem: Option<String>,
}

fn status() -> SupportStatus {
    let mut status = SupportStatus {
        message: "Import the setup profile Dovie gave you.".into(),
        enrolled: false,
        online: false,
        ready: false,
        active: false,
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
            status.message = "Can't reach the support server. Retrying…".into();
            status.problem = Some(error.to_string());
            return status;
        }
    };
    status.online = true;
    status.active = state.grant.is_some();
    status.ready = state.requests.iter().any(|request| {
        (request.direction == "incoming" && request.status == "accepted")
            || (request.direction == "outgoing" && request.status == "pending")
    });
    status.message = if let Some(grant) = state.grant {
        let remaining = grant.expires.saturating_sub(state.server_time).div_ceil(60);
        let mode = if grant.mode == "timed" {
            "Timed"
        } else {
            "Attended"
        };
        format!("{mode} access expires in {remaining} min.")
    } else if let Ok(message) =
        client::data_path().and_then(|root| Ok(std::fs::read_to_string(root.join("agent-error"))?))
    {
        message
    } else if status.ready {
        "Dovie is ready. Start remote help when you're ready.".into()
    } else if !state.requests.is_empty() {
        "Waiting for Dovie to answer.".into()
    } else {
        "Remote access is off.".into()
    };
    status
}

struct SupportControls {
    status: Label,
    setup: Button,
    note: MultilineEntry,
    request: Button,
    start: Button,
    stop: Button,
    hours: Spinbox,
    allow: Button,
}

impl SupportControls {
    fn refresh(&mut self, ui: &mut UI, state: SupportStatus) {
        self.status.set_text(&state.message);
        if state.enrolled {
            self.setup.hide();
        } else {
            self.setup.show();
        }
        ui.set_enabled(self.note.clone(), state.online);
        ui.set_enabled(self.request.clone(), state.online);
        ui.set_enabled(
            self.start.clone(),
            state.online && (state.ready || state.active),
        );
        self.start.set_text(if state.active {
            "Start remote help again"
        } else {
            "Start remote help"
        });
        ui.set_enabled(
            self.stop.clone(),
            state.active || (state.enrolled && !state.online),
        );
        ui.set_enabled(self.hours.clone(), state.online && !state.active);
        ui.set_enabled(self.allow.clone(), state.online && !state.active);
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
                    Action::Start => "Start remote help",
                    Action::Allow(_) => "Allow timed access",
                    Action::End => "End remote access",
                    Action::Update => "Check for updates",
                    Action::Uninstall(..) => unreachable!(),
                };
                match action(item) {
                    Ok(message) => {
                        updates.queue_main(move |out| out.borrow_mut().feedback.set_text(&message))
                    }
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
            Err(mpsc_timeout) if mpsc_timeout == std::sync::mpsc::RecvTimeoutError::Timeout => {
                let message = status();
                if message.problem != last_poll_error {
                    if let Some(error) = &message.problem {
                        diagnostics::record("Check support status", error);
                    }
                    last_poll_error = message.problem.clone();
                }
                updates.queue_main(move |output| {
                    let mut output = output.borrow_mut();
                    let WorkerOutput { ui, support, .. } = &mut *output;
                    support.refresh(ui, message);
                });
                next = Instant::now() + Duration::from_secs(15);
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
        if let Ok(client) = client::load() {
            if let Ok(state) = client.state() {
                if let Some(request) = state.requests.iter().find(|r| r.direction == "outgoing") {
                    if request.id.to_string() != seen && !client::uninstall_pending() {
                        if std::process::Command::new(&gui).spawn().is_ok() {
                            seen = request.id.to_string();
                            std::fs::write(&marker, &seen)?;
                        }
                    }
                }
            }
        }
        for _ in 0..25 {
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
            if let Err(error) = client::supervise() {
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
                    let _ = client.send("end", json!({}));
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
            if let Err(error) = updates::apply() {
                diagnostics::record("Apply update", &error.to_string());
            }
            return;
        }
        _ => {}
    }
    let ui = UI::init().expect("A graphical desktop is required");
    let window = Rc::new(RefCell::new(Window::new(
        &ui,
        "Request help from Dovie",
        520,
        380,
        WindowType::NoMenubar,
    )));
    window.borrow_mut().set_margined(true);
    let uninstalling = Rc::new(Cell::new(false));
    let close_ui = ui.clone();
    let busy = uninstalling.clone();
    window.borrow_mut().on_closing(&ui, move |_| {
        if !busy.get() {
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
    start.on_clicked(move |_| send(&start_sender, Action::Start));
    start.disable();
    session_actions.append(start.clone(), LayoutStrategy::Compact);
    let mut stop = Button::new("End remote access");
    let stop_sender = sender.clone();
    stop.on_clicked(move |_| send(&stop_sender, Action::End));
    stop.disable();
    session_actions.append(stop.clone(), LayoutStrategy::Compact);
    session.append(session_actions, LayoutStrategy::Compact);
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
    timed_page.append(
        Label::new("Dovie can connect without asking during this window."),
        LayoutStrategy::Compact,
    );
    timed_page.append(
        Label::new("You can end access early from Remote access above."),
        LayoutStrategy::Compact,
    );
    let mut duration = HorizontalBox::new();
    duration.set_padded(true);
    duration.append(Label::new("Allow access for"), LayoutStrategy::Compact);
    let mut hours = Spinbox::new(1, 720);
    hours.disable();
    duration.append(hours.clone(), LayoutStrategy::Compact);
    duration.append(Label::new("hours"), LayoutStrategy::Compact);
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
    let mut check = Button::new("Check for updates");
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
                status: label,
                setup,
                note,
                request,
                start,
                stop,
                hours,
                allow,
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
