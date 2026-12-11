#![cfg_attr(windows, windows_subsystem = "windows")]

mod client;
mod uninstall;
mod updates;

use libui::EventQueueWithData;
use libui::controls::{Button, Entry, HorizontalBox, Label, MultilineEntry, Spinbox, VerticalBox};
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
    Uninstall(uninstall::Plan),
}

struct WorkerOutput {
    ui: UI,
    status: Label,
    uninstall_notice: Label,
    confirm: Button,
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

fn status() -> String {
    let Ok(bound) = client::load() else {
        return "Import the setup profile from Dovie.".into();
    };
    let Ok(state) = bound.state() else {
        return "Support server unavailable. Will retry.".into();
    };
    if let Some(grant) = state.grant {
        let remaining = grant.expires.saturating_sub(state.server_time).div_ceil(60);
        let mode = if grant.mode == "timed" {
            "Timed access"
        } else {
            "Attended access"
        };
        return format!("{mode} expires in {remaining} min.");
    }
    if let Ok(root) = client::data_directory() {
        if let Ok(message) = std::fs::read_to_string(root.join("agent-error")) {
            return message;
        }
    }
    if state
        .requests
        .iter()
        .any(|r| r.direction == "outgoing" || r.status == "accepted")
    {
        return "Dovie is ready. Click Start remote help when you are ready.".into();
    }
    if !state.requests.is_empty() {
        return "Waiting for Dovie to answer.".into();
    }
    "Ready. Remote access is off.".into()
}

fn worker(
    actions: Receiver<Action>,
    updates: EventQueueWithData<RefCell<WorkerOutput>>,
    check_update: bool,
) {
    if check_update {
        let _ = crate::updates::check();
    }
    let mut next = Instant::now();
    loop {
        match actions.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Ok(Action::Uninstall(plan)) => {
                let outcome = plan.remove().map_err(|error| error.to_string());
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
                            *output.plan.borrow_mut() = Some(plan);
                            output.confirm.enable();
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
                let outcome =
                    action(item).unwrap_or_else(|error| format!("Could not finish: {error}"));
                updates.queue_main(move |output| output.borrow_mut().status.set_text(&outcome));
                next = Instant::now() + Duration::from_secs(8);
            }
            Err(mpsc_timeout) if mpsc_timeout == std::sync::mpsc::RecvTimeoutError::Timeout => {
                let message = status();
                updates.queue_main(move |output| output.borrow_mut().status.set_text(&message));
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
        Some("--supervise") => {
            if let Err(error) = client::supervise() {
                eprintln!("{error}");
                if client::uninstall_pending() {
                    return;
                }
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
            let _ = watch();
            return;
        }
        Some("--apply-update") => {
            let _ = updates::apply();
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
    let label = Label::new("Checking support status…");
    panel.append(label.clone(), LayoutStrategy::Compact);
    let mut setup = Button::new("Import setup profile");
    let picker = Rc::clone(&window);
    let setup_sender = sender.clone();
    setup.on_clicked(move |_| {
        if let Some(path) = picker.borrow().open_file() {
            send(&setup_sender, Action::Enroll(path));
        }
    });
    panel.append(setup, LayoutStrategy::Compact);
    panel.append(
        Label::new("What do you need help with?"),
        LayoutStrategy::Compact,
    );
    let note = Entry::new();
    let note_input = note.clone();
    panel.append(note, LayoutStrategy::Compact);
    let mut request = Button::new("Request help");
    let request_sender = sender.clone();
    request.on_clicked(move |_| send(&request_sender, Action::Ask(note_input.value())));
    panel.append(request, LayoutStrategy::Compact);
    let start_sender = sender.clone();
    let mut start = Button::new("Start remote help");
    start.on_clicked(move |_| send(&start_sender, Action::Start));
    panel.append(start, LayoutStrategy::Compact);

    panel.append(
        Label::new("Allow Dovie to connect without asking for this many hours"),
        LayoutStrategy::Compact,
    );
    let hours = Spinbox::new(1, 720);
    let input = hours.clone();
    panel.append(hours, LayoutStrategy::Compact);
    let mut allow = Button::new("Allow timed access");
    let allow_sender = sender.clone();
    allow.on_clicked(move |_| send(&allow_sender, Action::Allow(input.value() as u16)));
    panel.append(allow, LayoutStrategy::Compact);
    let mut stop = Button::new("End remote access");
    let stop_sender = sender.clone();
    stop.on_clicked(move |_| send(&stop_sender, Action::End));
    panel.append(stop, LayoutStrategy::Compact);
    let mut check = Button::new("Check for updates now");
    let update_sender = sender.clone();
    check.on_clicked(move |_| send(&update_sender, Action::Update));
    panel.append(check, LayoutStrategy::Compact);
    let mut tools = HorizontalBox::new();
    tools.set_padded(true);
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
    tools.append(about, LayoutStrategy::Compact);

    let mut uninstall_window = details_window(&ui, "Uninstall Request Help");
    let (mut inventory, mut uninstall_panel) = details_panel();
    let mut notice = Label::new("");
    uninstall_panel.append(notice.clone(), LayoutStrategy::Compact);
    let mut buttons = HorizontalBox::new();
    buttons.set_padded(true);
    let mut confirm = Button::new("Uninstall everything listed");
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
    let mut cancel_during_work = cancel.clone();
    let mut progress = notice.clone();
    let busy = uninstalling.clone();
    let approved_plan = plan.clone();
    confirm.on_clicked(move |button| {
        if busy.get() {
            return;
        }
        let Some(next) = approved_plan.borrow_mut().take() else {
            return;
        };
        match sender.try_send(Action::Uninstall(next)) {
            Ok(()) => {
                busy.set(true);
                button.disable();
                cancel_during_work.disable();
                progress.set_text("Ending remote access and removing Request Help…");
            }
            Err(TrySendError::Full(Action::Uninstall(next))) => {
                *approved_plan.borrow_mut() = Some(next);
                progress.set_text("Request Help is busy. Try again in a moment.");
            }
            Err(_) => progress.set_text("Close Request Help and try again."),
        }
    });
    buttons.append(cancel.clone(), LayoutStrategy::Compact);
    buttons.append(confirm.clone(), LayoutStrategy::Compact);
    uninstall_panel.append(buttons, LayoutStrategy::Compact);
    uninstall_window.set_child(uninstall_panel);
    let notice_for_worker = notice.clone();
    let plan_for_worker = plan.clone();
    let busy = uninstalling.clone();
    let mut open_uninstall = move || {
        if busy.get() {
            return;
        }
        match uninstall::Plan::current() {
            Ok(next) => {
                inventory.set_value(&next.description());
                *plan.borrow_mut() = Some(next);
            }
            Err(error) => {
                inventory.set_value(&format!("Could not inspect this installation. {error}"));
                *plan.borrow_mut() = None;
            }
        }
        notice.set_text("");
        uninstall_window.show();
    };
    let output = EventQueueWithData::new(
        &ui,
        RefCell::new(WorkerOutput {
            ui: ui.clone(),
            status: label,
            uninstall_notice: notice_for_worker,
            confirm,
            cancel,
            uninstalling,
            plan: plan_for_worker,
        }),
    );
    thread::spawn(move || worker(actions, output, !uninstall_only));
    let mut uninstall = Button::new("Uninstall…");
    if uninstall_only {
        open_uninstall();
    } else {
        uninstall.on_clicked(move |_| open_uninstall());
    }
    tools.append(uninstall, LayoutStrategy::Compact);
    panel.append(tools, LayoutStrategy::Compact);
    window.borrow_mut().set_child(panel);
    if !uninstall_only {
        window.borrow_mut().show();
    }
    ui.main();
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
