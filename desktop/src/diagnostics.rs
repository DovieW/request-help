use crate::client::{self, Result};
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, Write};
use std::time::{SystemTime, UNIX_EPOCH};

const LIMIT: usize = 32 * 1024;

pub fn record(operation: &str, error: &str) {
    if client::uninstall_pending() {
        return;
    }
    if let Err(error) = append(operation, error) {
        eprintln!("Could not save diagnostics: {error}");
    }
}

fn append(operation: &str, error: &str) -> Result<()> {
    let mut log = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(client::data_directory()?.join("diagnostics.log"))?;
    fs2::FileExt::lock_exclusive(&log)?;
    let mut contents = String::new();
    log.read_to_string(&mut contents)?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let message: String = error
        .chars()
        .take(1200)
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    contents.push_str(&format!("[{stamp}] {operation} · {message}\n"));
    if contents.len() > LIMIT {
        let start = contents.len() - LIMIT;
        let next_line = contents.as_bytes()[start..]
            .iter()
            .position(|&byte| byte == b'\n');
        contents.drain(..start + next_line.map_or(0, |index| index + 1));
    }
    log.rewind()?;
    log.write_all(contents.as_bytes())?;
    log.set_len(contents.len() as u64)?;
    Ok(())
}

pub fn history() -> Result<String> {
    let file = client::data_path()?.join("diagnostics.log");
    match fs::File::open(file) {
        Ok(mut log) => {
            fs2::FileExt::lock_shared(&log)?;
            let mut text = String::new();
            log.read_to_string(&mut text)?;
            Ok(text)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error.into()),
    }
}
