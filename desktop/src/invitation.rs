//! Consent-first one-time client. No profile or login item is written by default.
use crate::client::{self, Result};
use libui::EventQueueWithData;
use libui::controls::{Button, HorizontalBox, Label, VerticalBox};
use libui::prelude::*;
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::Duration;

const MAGIC: &[u8] = b"REQUEST-HELP-INVITE:1\n";

fn read_ticket(mut file: impl Read + Seek) -> Result<Option<String>> {
    let length = file.seek(SeekFrom::End(0))?;
    if length < MAGIC.len() as u64 {
        return Ok(None);
    }
    file.seek(SeekFrom::End(-(MAGIC.len() as i64)))?;
    let mut marker = vec![0; MAGIC.len()];
    file.read_exact(&mut marker)?;
    if marker != MAGIC {
        return Ok(None);
    }
    let invalid = "This invitation is incomplete. Download a fresh copy from Dovie’s link.";
    if !(MAGIC.len() as u64 + 76..=33 * 1024 * 1024).contains(&length) {
        return Err(invalid.into());
    }
    let size = length as usize - MAGIC.len() - 32;
    file.rewind()?;
    let mut body = vec![0; size];
    file.read_exact(&mut body)?;
    let mut expected = [0; 32];
    file.read_exact(&mut expected)?;
    let raw = &body[size - 43..];
    if Sha256::digest(&body)[..] != expected
        || !raw
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
    {
        return Err(invalid.into());
    }
    Ok(Some(std::str::from_utf8(raw)?.to_owned()))
}

enum Choice {
    Start,
    Files(String, &'static str),
    #[cfg(windows)]
    Keep,
    End,
    Close,
}

struct View {
    ui: UI,
    window: Window,
    start: Button,
    stop: Button,
    status: Label,
    file_detail: Label,
    file_prompt: Rc<RefCell<Option<String>>>,
    file_row: HorizontalBox,
    file_actions: [Button; 3],
    keep: Button,
    keep_detail: Label,
    installed: bool,
    feedback: Label,
    rendered: Option<(String, String, bool)>,
}

impl View {
    fn show_grant(&mut self, grant: &client::Grant, stamp: u64) {
        *self.file_prompt.borrow_mut() = grant.files_id.clone();
        let next = (
            grant.description(stamp),
            grant.files.clone(),
            self.installed,
        );
        if self.rendered.as_ref() == Some(&next) {
            return;
        }
        self.status.set_text(&next.0);
        self.rendered = Some(next);
        self.file_detail.set_text(grant.file_message());
        if grant.file_message().is_empty() {
            self.file_detail.hide();
        } else {
            self.file_detail.show();
        }
        if cfg!(windows)
            && !self.installed
            && grant.files == "off"
            && matches!(
                grant.desktop.as_str(),
                "starting" | "ready" | "disconnected"
            )
        {
            self.keep.show();
            self.keep_detail.show();
        } else {
            self.keep.hide();
            self.keep_detail.hide();
        }
        for (i, button) in self.file_actions.iter_mut().enumerate() {
            let show = if i == 2 {
                matches!(grant.files.as_str(), "approved" | "opening" | "connected")
            } else {
                grant.files == "requested"
            };
            if show {
                button.show();
            } else {
                button.hide();
            }
        }
        if matches!(
            grant.files.as_str(),
            "requested" | "approved" | "opening" | "connected"
        ) {
            self.file_row.show();
        } else {
            self.file_row.hide();
        }
        crate::redraw_after_layout(&self.window);
    }

    fn ended(&mut self, error: Option<String>) {
        self.status.set_text(&error.unwrap_or_else(|| {
            if self.installed {
                "Remote access is off. Open Request Help again for future requests.".to_owned()
            } else {
                "Remote access is off. Ask Dovie for a new link to start again.".to_owned()
            }
        }));
        self.start.hide();
        self.keep.hide();
        self.keep_detail.hide();
        self.stop.set_text("Close");
        self.stop.enable();
        self.file_detail.hide();
        self.file_row.hide();
        self.feedback.set_text("");
        for button in &mut self.file_actions {
            button.hide();
        }
        crate::redraw_after_layout(&self.window);
    }
}

type Output = EventQueueWithData<RefCell<View>>;

fn serve(ticket: String, rx: Receiver<Choice>, out: Output, cancel: Arc<AtomicBool>) {
    let (client, initial) = loop {
        match rx.recv() {
            Ok(Choice::Start) if !cancel.load(Ordering::Acquire) => match client::claim(&ticket) {
                Ok(claim) => break claim,
                Err(error) => {
                    let message = error.to_string();
                    out.queue_main(move |v| {
                        let mut v = v.borrow_mut();
                        v.status.set_text(&message);
                        v.start.enable();
                        v.stop.set_text("Close");
                    });
                }
            },
            _ => {
                out.queue_main(|v| v.borrow().ui.quit());
                return;
            }
        }
    };
    drop(ticket);
    let id = initial.id.clone();
    let runner = client.clone();
    let stop = cancel.clone();
    let agent = thread::spawn(move || -> std::result::Result<(), String> {
        let run = || -> Result<()> {
            let folder = tempfile::Builder::new().prefix("RequestHelp-").tempdir()?;
            client::run_agent(&runner, folder.path(), &initial.id, || {
                stop.load(Ordering::Acquire)
            })
        };
        let result = run();
        let _ = runner.finish(&initial.id);
        result.map_err(|e| e.to_string())
    });
    out.queue_main(|v| {
        let mut v = v.borrow_mut();
        v.start.hide();
        let (width, height) = v.window.content_size();
        if height < 278 {
            v.window.set_content_size(width, 278);
        }
        v.stop.set_text("End remote access");
        v.status.set_text("Starting one-time help…");
    });
    let mut closing = false;
    while !agent.is_finished() {
        match rx.recv_timeout(Duration::from_millis(1200)) {
            Ok(Choice::Close) | Err(RecvTimeoutError::Disconnected) => {
                closing = true;
                cancel.store(true, Ordering::Release);
                break;
            }
            Ok(Choice::End) => {
                cancel.store(true, Ordering::Release);
                break;
            }
            Ok(Choice::Files(prompt, action)) if !cancel.load(Ordering::Acquire) => {
                match client.files(&id, &prompt, action) {
                    Ok(_) => out.queue_main(|v| v.borrow_mut().feedback.set_text("")),
                    Err(_) => out.queue_main(|v| {
                        v.borrow_mut()
                            .feedback
                            .set_text("File request unavailable. Check with Dovie.")
                    }),
                }
            }
            #[cfg(windows)]
            Ok(Choice::Keep) if !cancel.load(Ordering::Acquire) => {
                let saved = client.keep(&id).map_err(|e| e.to_string());
                out.queue_main(move |view| {
                    let mut v = view.borrow_mut();
                    match saved {
                        Ok(()) => {
                            v.installed = true;
                            v.keep.hide();
                            v.keep_detail.hide();
                            v.feedback.set_text(
                                "Installed. Use the desktop shortcut for future requests.",
                            );
                        }
                        Err(why) => {
                            v.keep.enable();
                            v.feedback
                                .set_text(&format!("Couldn’t finish installation. {why}"));
                        }
                    }
                });
            }
            _ => {}
        }
        if cancel.load(Ordering::Acquire) {
            continue;
        }
        match client.state() {
            Ok(state) => {
                if let Some(grant) = state.grant.filter(|g| g.id == id) {
                    out.queue_main(move |v| v.borrow_mut().show_grant(&grant, state.server_time));
                } else {
                    cancel.store(true, Ordering::Release);
                }
            }
            Err(_) => {
                cancel.store(true, Ordering::Release);
            }
        }
    }
    let result = agent.join();
    if closing {
        out.queue_main(|v| v.borrow().ui.quit());
        return;
    }
    let message = match result {
        Ok(Ok(())) => None,
        Ok(Err(why)) => Some(format!("Remote access is off. {why}")),
        Err(_) => Some("The support app stopped. Contact Dovie for a new link.".to_owned()),
    };
    out.queue_main(move |v| v.borrow_mut().ended(message));
    // An End click may still be queued while the agent exits.
    while let Ok(choice) = rx.recv() {
        if matches!(choice, Choice::Close) {
            break;
        }
    }
    out.queue_main(|v| v.borrow().ui.quit());
}

pub fn launch_if_invited() -> bool {
    let invitation = std::env::current_exe()
        .and_then(File::open)
        .map_err(Into::into)
        .and_then(read_ticket);
    let ticket = match invitation {
        Ok(None) => return false,
        Ok(Some(ticket)) => ticket,
        Err(error) => {
            let ui = UI::init().expect("A graphical desktop is required");
            let window = Window::new(&ui, "Request Help", 440, 140, WindowType::NoMenubar);
            window.modal_err("Couldn’t open the invitation", &error.to_string());
            return true;
        }
    };
    let ui = UI::init().expect("A graphical desktop is required");
    let mut window = Window::new(
        &ui,
        "One-time help from Dovie",
        540,
        222,
        WindowType::NoMenubar,
    );
    window.set_margined(true);
    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let close = tx.clone();
    let stop_signal = cancel.clone();
    window.on_closing(&ui, move |_| {
        stop_signal.store(true, Ordering::Release);
        let _ = close.send(Choice::Close);
    });
    let mut panel = VerticalBox::new();
    panel.set_padded(true);
    let mut information = VerticalBox::new();
    information.set_padded(true);
    for text in [
        "Close private documents before you start.",
        "Dovie can see and control your screen for up to 30 minutes.",
        "You’ll be asked before screen control and separately for file access.",
        "Close this window at any time to stop.",
    ] {
        information.append(Label::new(text), LayoutStrategy::Compact);
    }
    panel.append(
        crate::group("One-time support", information),
        LayoutStrategy::Compact,
    );
    let status = Label::new("Remote access is off.");
    panel.append(status.clone(), LayoutStrategy::Compact);
    let mut buttons = HorizontalBox::new();
    buttons.set_padded(true);
    let mut start = Button::new("Start one-time help");
    let launch = tx.clone();
    let mut progress = status.clone();
    start.on_clicked(move |button| {
        button.disable();
        progress.set_text("Checking your invitation…");
        let _ = launch.send(Choice::Start);
    });
    let mut stop = Button::new("Close");
    let stop_tx = tx.clone();
    let stop_signal = cancel.clone();
    let mut stopping = status.clone();
    stop.on_clicked(move |button| {
        stop_signal.store(true, Ordering::Release);
        let choice = if button.text() == "Close" {
            Choice::Close
        } else {
            Choice::End
        };
        stopping.set_text("Ending remote access…");
        button.disable();
        let _ = stop_tx.send(choice);
    });
    buttons.append(start.clone(), LayoutStrategy::Stretchy);
    buttons.append(stop.clone(), LayoutStrategy::Stretchy);
    panel.append(buttons, LayoutStrategy::Compact);
    let mut file_detail = Label::new("");
    file_detail.hide();
    panel.append(file_detail.clone(), LayoutStrategy::Compact);
    let mut files = HorizontalBox::new();
    files.set_padded(true);
    let file_prompt: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let mut file_actions = [
        Button::new("Allow file management"),
        Button::new("Decline files"),
        Button::new("End file access"),
    ];
    for (button, action) in file_actions.iter_mut().zip(["approve", "decline", "stop"]) {
        let file_tx = tx.clone();
        let current = file_prompt.clone();
        button.on_clicked(move |_| {
            if let Some(id) = current.borrow().as_ref() {
                let _ = file_tx.send(Choice::Files(id.clone(), action));
            }
        });
        button.hide();
        files.append(button.clone(), LayoutStrategy::Stretchy);
    }
    files.hide();
    panel.append(files.clone(), LayoutStrategy::Compact);
    let feedback = Label::new("");
    let mut keep_detail = Label::new("Optional · Get requests at sign-in and choose each time.");
    keep_detail.hide();
    panel.append(keep_detail.clone(), LayoutStrategy::Compact);
    let mut keep = Button::new("Install for future requests");
    #[cfg(windows)]
    {
        let install = tx.clone();
        let mut label = feedback.clone();
        keep.on_clicked(move |button| {
            button.disable();
            label.set_text("Installing for this Windows account…");
            let _ = install.send(Choice::Keep);
        });
    }
    keep.hide();
    panel.append(keep.clone(), LayoutStrategy::Compact);
    panel.append(feedback.clone(), LayoutStrategy::Compact);
    window.set_child(panel);
    let updates = EventQueueWithData::new(
        &ui,
        RefCell::new(View {
            ui: ui.clone(),
            window: window.clone(),
            start,
            stop,
            status,
            file_detail,
            file_row: files,
            file_actions,
            file_prompt,
            keep,
            keep_detail,
            installed: false,
            feedback,
            rendered: None,
        }),
    );
    let worker = thread::spawn(move || serve(ticket, rx, updates, cancel));
    window.show();
    ui.main();
    cancel_worker(tx, worker);
    true
}

fn cancel_worker(tx: mpsc::Sender<Choice>, worker: thread::JoinHandle<()>) {
    let _ = tx.send(Choice::Close);
    let _ = worker.join();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn clean_build_is_not_an_invitation() {
        assert!(read_ticket(Cursor::new(b"MZclean")).unwrap().is_none());
    }

    #[test]
    fn valid_and_damaged_invites() {
        let ticket = "u".repeat(43);
        let mut file = format!("MZfixture{ticket}").into_bytes();
        file.extend(Sha256::digest(&file));
        file.extend(MAGIC);
        assert_eq!(read_ticket(Cursor::new(&file)).unwrap(), Some(ticket));
        file[3] ^= 1;
        assert!(read_ticket(Cursor::new(&file)).is_err());
        assert!(read_ticket(Cursor::new(MAGIC)).is_err());
    }
}
