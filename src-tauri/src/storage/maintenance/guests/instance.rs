use super::super::{checked_metadata, compact, hull, read_file, Identity};
use super::{valid_name, Status, CHANGED, LIMIT};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, Metadata},
    os::unix::fs::MetadataExt,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

pub(super) fn owned(path: &Path, device: u64) -> Option<Metadata> {
    checked_metadata(path).ok()?.filter(|info| {
        info.dev() == device && info.uid() == unsafe { libc::geteuid() } && info.mode() & 0o022 == 0
    })
}

pub(super) fn names(
    root: &Path,
    device: Option<u64>,
    cancel: &AtomicBool,
) -> Result<Vec<String>, String> {
    let Some(device) = device else {
        return Ok(Vec::new());
    };
    let error = "Tugboat could not verify the Hull instance list.";
    if !owned(root, device).is_some_and(|info| info.is_dir()) {
        return Err(error.into());
    }
    fs::read_dir(root)
        .map_err(|_| error)?
        .enumerate()
        .map(|(position, entry)| {
            if position >= LIMIT || cancel.load(Ordering::Acquire) {
                return Err("The Hull instance scan stopped before it finished.".into());
            }
            let name = entry
                .map_err(|_| error)?
                .file_name()
                .into_string()
                .map_err(|_| error)?;
            if !valid_name(&name) {
                return Err(error.into());
            }
            Ok(name)
        })
        .collect()
}

pub(super) fn activity(path: &Path, name: &str, device: u64) -> Option<Status> {
    if !owned(path, device)?.is_dir() {
        return None;
    }
    let file = path.join("state.json");
    owned(&file, device)?;
    let bytes = read_file(&file, 1024 * 1024).ok()??;
    let state: hull::Activity = serde_json::from_slice(&bytes).ok()?;
    match (state.status.as_str(), state.pid) {
        _ if state.id != name => None,
        ("stopped", 0) => Some(Status::Stopped),
        ("running" | "starting", _) => Some(Status::Running),
        _ => None,
    }
}

pub(super) fn writable_disk(path: &Path, device: u64) -> Option<Metadata> {
    let disk = owned(&path.join("rootfs-upper.ext4"), device)?;
    (disk.is_file() && disk.nlink() == 1).then_some(disk)
}

fn stamp(info: &Metadata) -> Result<String, String> {
    compact::stamp(info, &Identity::read(info)?)
}

pub(super) fn instance_stamp(path: &Path, device: u64) -> Result<String, String> {
    let directory = owned(path, device)
        .filter(Metadata::is_dir)
        .ok_or(CHANGED)?;
    let state = read_file(&path.join("state.json"), 1024 * 1024)?.ok_or(CHANGED)?;
    let disk = match checked_metadata(&path.join("rootfs-upper.ext4")).map_err(|_| CHANGED)? {
        Some(_) => stamp(&writable_disk(path, device).ok_or(CHANGED)?)?,
        None => String::new(),
    };
    Ok(format!(
        "{}:{}:{}",
        stamp(&directory)?,
        crate::hash::hex(Sha256::digest(state)),
        disk
    ))
}
