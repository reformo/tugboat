use super::{checked_metadata, read_file, Project, INVALID_INDEX, LIMIT};
use serde_json::Value;
use std::{os::unix::fs::MetadataExt, path::Path};

pub(super) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

pub(in crate::storage::maintenance) fn sessions(state: &Path) -> Result<Value, String> {
    let file = state.join("sessions.json");
    let Some(info) = checked_metadata(&file).map_err(|_| INVALID_INDEX)? else {
        return Ok(serde_json::json!({}));
    };
    if info.uid() != unsafe { libc::geteuid() } || info.mode() & 0o077 != 0 {
        return Err(INVALID_INDEX.into());
    }
    let bytes = read_file(&file, 1024 * 1024)
        .map_err(|_| INVALID_INDEX)?
        .ok_or(INVALID_INDEX)?;
    let index: Value = serde_json::from_slice(&bytes).map_err(|_| INVALID_INDEX)?;
    let entries = index.as_object().ok_or(INVALID_INDEX)?;
    if entries.len() > LIMIT
        || entries.iter().any(|(key, entry)| {
            key.is_empty()
                || key.len() > 255
                || key.chars().any(char::is_control)
                || !entry["sandbox"].as_str().is_some_and(valid_name)
        })
    {
        return Err(INVALID_INDEX.into());
    }
    Ok(index)
}

pub(super) fn protect_folders(
    instance: &Path,
    index: &Value,
    records: &Path,
    projects: &[Project],
) -> Result<(), String> {
    use super::super::overlaps;
    let conflict = "The guest overlaps a protected folder.";
    if overlaps(instance, records)
        || projects
            .iter()
            .any(|project| overlaps(instance, &project.path))
    {
        return Err(conflict.into());
    }
    let folders = index
        .as_object()
        .ok_or(INVALID_INDEX)?
        .values()
        .flat_map(|entry| [entry.get("home"), entry.get("project")])
        .flatten();
    for folder in folders {
        let path = folder
            .as_str()
            .filter(|path| path.len() < libc::PATH_MAX as usize)
            .ok_or(INVALID_INDEX)?;
        let resolved = crate::storage::data_location::resolved_share(Path::new(path))
            .map_err(|_| INVALID_INDEX)?;
        if overlaps(instance, &resolved) {
            return Err(conflict.into());
        }
    }
    Ok(())
}

pub(super) fn restriction(
    name: &str,
    reference: Option<&str>,
    index: &Value,
    project: Option<&Project>,
) -> Option<&'static str> {
    let Some(reference) = reference else {
        return (name.starts_with("brig-") || project.is_some())
            .then_some("Brig session not verified.");
    };
    let session = &index[reference];
    if session["runtime"] != "hull"
        || !session["home"]
            .as_str()
            .is_some_and(|home| Path::new(home).is_absolute())
        || !reference
            .split('@')
            .all(crate::desktop::settings::valid_identifier)
        || reference.matches('@').count() > 1
        || name != format!("brig-{}", reference.replace('@', "-"))
    {
        return Some("Brig session not verified.");
    }
    if session.get("ephemeral").is_some_and(|value| value != false) {
        return Some("Brig would also delete the guest home.");
    }
    if project.is_some_and(|project| {
        project.require_active().is_err()
            || project.stage != crate::projects::ProjectStage::Ready
            || project.reference() != reference
    }) {
        return Some("Stop the project and finish any pending changes.");
    }
    None
}
