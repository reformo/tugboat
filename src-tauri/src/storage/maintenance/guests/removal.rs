use super::super::{
    checked_metadata, compact, hull, require_guest_terminals_idle, Identity, Runtime,
};
use super::{
    index::protect_folders, instance::instance_stamp, list, sessions, valid_name, Guest, CHANGED,
};
use crate::{
    platform::{command, runtime},
    storage,
};
use std::{os::unix::fs::MetadataExt, sync::atomic::AtomicBool, time::Duration};

#[derive(PartialEq, Eq)]
pub(in crate::storage::maintenance) struct Target {
    sandbox: String,
    reference: Option<String>,
    project: Option<(String, crate::projects::EnvironmentId)>,
    session: Option<serde_json::Value>,
    image: Identity,
    mount: Identity,
    instance: String,
}

pub(in crate::storage::maintenance) fn inspect(
    runtime: &Runtime,
    sandbox: &str,
    reference: Option<&str>,
) -> Result<(Target, Guest, String), String> {
    if !valid_name(sandbox) || reference.is_some_and(|value| value.len() > 255) {
        return Err("Invalid guest identifier.".into());
    }
    runtime::require_storage_maintenance()?;
    let store = hull::Store::resolve(runtime)?;
    let _lease = store.lease(runtime)?;
    let cancel = AtomicBool::new(false);
    let observation = store.observe(runtime, &cancel)?;
    if observation.availability != hull::Availability::Attached {
        return Err("The Hull store must be attached to review a guest.".into());
    }
    let image = observation.image.as_ref().ok_or(CHANGED)?;
    if image.uid() != unsafe { libc::geteuid() } || image.mode() & 0o022 != 0 {
        return Err("The Hull image does not have verified ownership.".into());
    }
    let mount = Identity::read(observation.mount.as_ref().ok_or(CHANGED)?)?;
    let index = sessions(&runtime.brig.state_directory()?)?;
    let projects = runtime.projects()?;
    let guest = list(&store, Some(mount.device), &index, &projects, &cancel)?
        .into_iter()
        .find(|row| row.sandbox == sandbox && row.reference.as_deref() == reference)
        .ok_or(CHANGED)?;
    if let Some(reason) = guest.blocked {
        return Err(reason.into());
    }
    let path = store.mount.join("instances").join(sandbox);
    protect_folders(&path, &index, runtime.records.path(), &projects)?;
    let project = projects
        .iter()
        .find(|project| reference == Some(project.reference().as_str()));
    if let Some(project) = project {
        require_guest_terminals_idle(Some(project))?;
        project.check_path()?;
        let home = runtime.project_home(project)?;
        if store.upper(project, &home, &index, mount.device).is_none() {
            return Err("The Brig session does not match the registered project.".into());
        }
    }
    let target = Target {
        sandbox: sandbox.into(),
        reference: guest.reference.clone(),
        project: project.map(|project| (project.id.clone(), project.environment_id.clone())),
        session: reference.map(|key| index[key].clone()),
        image: Identity::read(image)?,
        instance: instance_stamp(&path, mount.device)?,
        mount,
    };
    let image_stamp = compact::stamp(image, &target.image)?;
    Ok((target, guest, image_stamp))
}

pub(in crate::storage::maintenance) fn apply(
    runtime: &Runtime,
    reviewed: &Target,
) -> Result<String, String> {
    let _registry = storage::lock(&runtime.records.path().join("projects.json"))?;
    let (target, _, image_stamp) =
        inspect(runtime, &reviewed.sandbox, reviewed.reference.as_deref())?;
    if target != *reviewed {
        return Err(CHANGED.into());
    }
    let mut environment = runtime.brig.environment.clone();
    let hull = runtime::tool("hull").ok_or("Bundled Hull is unavailable.")?;
    let (tool, argument) = match &target.reference {
        Some(reference) => (&runtime.brig.executable, reference),
        None => (&hull, &target.sandbox),
    };
    if argument.starts_with("tugboat-project@") {
        let profiles = runtime.records.path().join("profiles");
        environment.insert("BRIG_PROFILE_DIR".into(), profiles.display().to_string());
    }
    environment.extend([
        ("BRIG_RUNTIME".into(), "hull".into()),
        ("BRIG_RUNTIME_BIN".into(), hull.display().to_string()),
        (
            "HOME".into(),
            runtime.brig.runtime_home()?.display().to_string(),
        ),
        (
            "TUGBOAT_REVIEWED_HULL_INSTANCE".into(),
            target.sandbox.clone(),
        ),
        ("TUGBOAT_REVIEWED_HULL_STAMP".into(), target.instance),
        ("TUGBOAT_REVIEWED_HULL_IMAGE".into(), image_stamp),
        (
            "TUGBOAT_REVIEWED_HULL_MOUNT".into(),
            format!("{}:{}", target.mount.device, target.mount.inode),
        ),
    ]);
    let output = command::run(
        tool,
        &["rm".into(), argument.clone()],
        None,
        &environment,
        Duration::from_secs(120),
        &AtomicBool::new(false),
    )?;
    if output.timed_out {
        return Err("Guest removal timed out. Analyze storage again to check the result.".into());
    }
    if output.exit_code != Some(0) || output.output_exceeded || output.cancelled {
        return Err("The runtime could not confirm guest removal. Check that the guest is stopped and analyze storage again.".into());
    }
    let store = hull::Store::resolve(runtime)?;
    if Identity::directory(&store.mount)? != target.mount
        || checked_metadata(&store.mount.join("instances").join(&target.sandbox))
            .map_err(|_| CHANGED)?
            .is_some()
        || sessions(&runtime.brig.state_directory()?)?
            .as_object()
            .ok_or(CHANGED)?
            .values()
            .any(|entry| entry["sandbox"] == target.sandbox)
    {
        return Err("Guest removal is incomplete. Analyze storage again.".into());
    }
    Ok(target.sandbox)
}
