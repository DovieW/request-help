#![cfg_attr(windows, windows_subsystem = "windows")]

mod client;
mod updates;

use libui::controls::{Button, Entry, Label, Spinbox, VerticalBox};
use libui::prelude::*;
use serde_json::json;
use std::cell::RefCell;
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
}

struct Snapshot {
    status: String,
}

fn action(action: Action) -> client::Result<String> {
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

fn worker(actions: Receiver<Action>, updates: SyncSender<Snapshot>) {
    let _ = crate::updates::check();
    let mut next = Instant::now();
    loop {
        match actions.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Ok(item) => {
                let outcome =
                    action(item).unwrap_or_else(|error| format!("Could not finish: {error}"));
                let _ = updates.try_send(Snapshot { status: outcome });
                next = Instant::now() + Duration::from_secs(8);
            }
            Err(mpsc_timeout) if mpsc_timeout == std::sync::mpsc::RecvTimeoutError::Timeout => {
                let _ = updates.try_send(Snapshot { status: status() });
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
    let root = client::data_directory()?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join("watch.lock"))?;
    fs2::FileExt::try_lock_exclusive(&lock)?;
    let marker = root.join("last-outgoing");
    let gui = match std::env::args_os().nth(2) {
        Some(path) => std::path::PathBuf::from(path),
        None => std::env::current_exe()?,
    };
    let mut seen = std::fs::read_to_string(&marker).unwrap_or_default();
    loop {
        if let Ok(client) = client::load() {
            if let Ok(state) = client.state() {
                if let Some(request) = state.requests.iter().find(|r| r.direction == "outgoing") {
                    if request.id.to_string() != seen {
                        if std::process::Command::new(&gui).spawn().is_ok() {
                            seen = request.id.to_string();
                            std::fs::write(&marker, &seen)?;
                        }
                    }
                }
            }
        }
        thread::sleep(Duration::from_secs(25));
    }
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("--supervise") => {
            if let Err(error) = client::supervise() {
                eprintln!("{error}");
                if let Ok(root) = client::data_directory() {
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
        330,
        WindowType::NoMenubar,
    )));
    window.borrow_mut().set_margined(true);
    let (sender, actions) = sync_channel(4);
    let (output, updates) = sync_channel(2);
    thread::spawn(move || worker(actions, output));

    let mut panel = VerticalBox::new();
    panel.set_padded(true);
    let mut label = Label::new("Checking support status…");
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
    check.on_clicked(move |_| send(&sender, Action::Update));
    panel.append(check, LayoutStrategy::Compact);
    window.borrow_mut().set_child(panel);
    window.borrow_mut().show();
    let mut events = ui.event_loop();
    events.on_tick(move || {
        while let Ok(snapshot) = updates.try_recv() {
            label.set_text(&snapshot.status);
        }
    });
    events.run_delay(200);
}
