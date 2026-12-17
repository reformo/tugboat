use super::{allocation, checked_metadata, hull, read_file, Project};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicBool, Ordering},
};

mod index;
mod instance;
mod removal;
#[cfg(test)]
mod tests;
pub(super) use index::sessions;
use index::{restriction, valid_name};
pub(super) use removal::{apply, inspect, Target};

const CHANGED: &str =
    "The guest or its storage changed. Analyze storage and review the guest again.";

const LIMIT: usize = 4096;
const INVALID_INDEX: &str =
    "Tugboat could not verify the Brig session list. Guest removal is unavailable.";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Guest {
    sandbox: String,
    reference: Option<String>,
    project_name: Option<String>,
    status: Status,
    writable_bytes: Option<u64>,
    blocked: Option<&'static str>,
}

#[derive(Serialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
enum Status {
    Running,
    Stopped,
    Unknown,
}

pub(super) fn list(
    store: &hull::Store,
    device: Option<u64>,
    index: &Value,
    projects: &[Project],
    cancel: &AtomicBool,
) -> Result<Vec<Guest>, String> {
    let mut names = BTreeMap::<String, Vec<&str>>::new();
    for (reference, session) in index.as_object().ok_or(INVALID_INDEX)? {
        let name = session["sandbox"].as_str().ok_or(INVALID_INDEX)?;
        names.entry(name.into()).or_default().push(reference);
    }
    let root = store.mount.join("instances");
    for name in instance::names(&root, device, cancel)? {
        names.entry(name).or_default();
    }
    let registered: BTreeMap<_, _> = projects
        .iter()
        .map(|project| {
            (
                format!("brig-{}-{}", project.profile, project.label),
                project,
            )
        })
        .collect();
    let mut guests = Vec::new();
    for (sandbox, references) in names {
        if cancel.load(Ordering::Acquire) {
            return Err("Storage scan canceled.".into());
        }
        let path = root.join(&sandbox);
        let status = device
            .and_then(|device| instance::activity(&path, &sandbox, device))
            .unwrap_or(Status::Unknown);
        let reference = references.first().copied();
        let project = registered.get(&sandbox).copied();
        let blocked = match status {
            Status::Running => Some("Stop this guest before removal."),
            Status::Unknown => Some("Hull instance unavailable or unverified."),
            Status::Stopped if references.len() > 1 => {
                Some("Multiple Brig sessions use this instance.")
            }
            Status::Stopped => restriction(&sandbox, reference, index, project),
        };
        let writable_bytes = device
            .filter(|_| status != Status::Unknown)
            .and_then(|device| instance::writable_disk(&path, device))
            .as_ref()
            .and_then(allocation);
        guests.push(Guest {
            sandbox,
            reference: reference.map(str::to_owned),
            project_name: project.map(|project| project.name.clone()),
            status,
            writable_bytes,
            blocked,
        });
    }
    Ok(guests)
}
