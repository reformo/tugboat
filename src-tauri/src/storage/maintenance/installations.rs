use super::{checked_metadata, hull, overlaps, require_guest_terminals_idle, Identity, Runtime};
use crate::{
    agents::AgentKind,
    environment::project_home,
    platform::{command, runtime},
    projects::{EnvironmentId, Project},
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    fs::File,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::Duration,
};

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Item {
    name: String,
    version: Option<String>,
    reason: String,
    allocated_bytes: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Review {
    #[serde(skip_serializing)]
    fingerprint: String,
    pub(super) candidates: Vec<Item>,
    pub(super) protected: Vec<Item>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Outcome {
    pub(super) removed: Vec<Item>,
    pub(super) skipped: Vec<Item>,
}

#[derive(Eq, PartialEq)]
struct Scope {
    home: Identity,
    cache: Option<Identity>,
    project: Identity,
    image: Identity,
    mount: Option<Identity>,
}

pub(super) struct Target {
    scope: Scope,
    fingerprint: String,
}

struct CheckedProject {
    project: Project,
    home: PathBuf,
    cache: PathBuf,
    scope: Scope,
    store: File,
}

impl CheckedProject {
    fn resolve(
        runtime: &Runtime,
        project_id: &str,
        environment: &EnvironmentId,
    ) -> Result<Self, String> {
        let projects = runtime.projects()?;
        let project = projects
            .iter()
            .find(|project| project.id == project_id && &project.environment_id == environment)
            .ok_or("The selected project or its environment changed.")?;
        project.require_active()?;
        project.require_no_image_update()?;
        project.check_path()?;
        require_guest_terminals_idle(Some(project))?;
        let home = runtime.project_home(project)?;
        let cache = runtime.brig.state_directory()?.join("agent-packages");
        if projects
            .iter()
            .any(|record| overlaps(&home, &record.path) || overlaps(&cache, &record.path))
        {
            return Err("A project folder overlaps installation storage.".into());
        }
        runtime
            .brig
            .require_private_cache([home.as_path(), runtime.records.path()])?;
        let home_identity =
            private_directory(&home)?.ok_or("This project has no verified guest home.")?;
        let cache_identity = private_directory(&cache)?;
        if cache_identity
            .as_ref()
            .is_some_and(|identity| identity.device != home_identity.device)
        {
            return Err("The package cache and guest home are on different volumes.".into());
        }
        let store = hull::Store::resolve(runtime)?;
        let lease = store.lease(runtime)?;
        let observation = store.observe(runtime, &AtomicBool::new(false))?;
        store.require_idle(&observation)?;
        project_home::require_unshared(&runtime.brig, project, &home)?;
        let scope = Scope {
            home: home_identity,
            cache: cache_identity,
            project: Identity::directory(&project.path)?,
            image: Identity::read(
                observation
                    .image
                    .as_ref()
                    .ok_or("The Hull backing image is unavailable.")?,
            )?,
            mount: observation.mount.as_ref().map(Identity::read).transpose()?,
        };
        Ok(Self {
            project: project.clone(),
            home,
            cache,
            scope,
            store: lease,
        })
    }
}

fn private_directory(path: &Path) -> Result<Option<Identity>, String> {
    let Some(info) =
        checked_metadata(path).map_err(|_| "Installation storage cannot be verified.")?
    else {
        return Ok(None);
    };
    if !info.is_dir() || info.uid() != unsafe { libc::geteuid() } || info.mode() & 0o077 != 0 {
        return Err("Installation storage does not have verified ownership.".into());
    }
    Identity::read(&info).map(Some)
}

pub(super) fn inspect(
    runtime: &Runtime,
    project_id: &str,
    environment: &EnvironmentId,
    agent: AgentKind,
) -> Result<(Target, String, Review), String> {
    runtime::require_storage_maintenance()?;
    let checked = CheckedProject::resolve(runtime, project_id, environment)?;
    let review: Review = run(runtime, &checked, agent, None)?;
    let target = Target {
        scope: checked.scope,
        fingerprint: review.fingerprint.clone(),
    };
    Ok((target, checked.project.name, review))
}

pub(super) fn apply(
    runtime: &Runtime,
    project_id: &str,
    environment: &EnvironmentId,
    agent: AgentKind,
    reviewed: &Target,
) -> Result<Outcome, String> {
    runtime::require_storage_maintenance()?;
    let checked = CheckedProject::resolve(runtime, project_id, environment)?;
    if reviewed.scope != checked.scope {
        return Err("The project, home or runtime changed. Review the installations again.".into());
    }
    run(runtime, &checked, agent, Some(&reviewed.fingerprint))
}

fn run<T: DeserializeOwned>(
    runtime: &Runtime,
    checked: &CheckedProject,
    agent: AgentKind,
    token: Option<&str>,
) -> Result<T, String> {
    let helper =
        runtime::tool("agent-updater").ok_or("The bundled agent updater is unavailable.")?;
    let mut arguments = vec![
        if token.is_some() {
            "storage-apply"
        } else {
            "storage-review"
        }
        .into(),
        agent.binary().into(),
        checked
            .cache
            .to_str()
            .ok_or("The package cache path is unsupported.")?
            .into(),
        checked
            .home
            .to_str()
            .ok_or("The guest home path is unsupported.")?
            .into(),
        checked.project.environment_id.to_string(),
    ];
    if let Some(token) = token {
        arguments.push(token.into());
    }
    let limit = if token.is_some() { 900 } else { 180 };
    let output = command::run_with_store_lease(
        &helper,
        &arguments,
        &runtime.brig.environment,
        Duration::from_secs(limit),
        &checked.store,
    )?;
    if output.cancelled || output.timed_out || output.output_exceeded {
        return Err(
            "The installation check was interrupted. Review again to recover any pending removal."
                .into(),
        );
    }
    if output.exit_code != Some(0) {
        let detail = output.stderr.trim();
        return Err(if detail.is_empty() || detail.len() > 512 {
            "The agent updater could not verify the installation review.".into()
        } else {
            detail.into()
        });
    }
    serde_json::from_str(&output.stdout)
        .map_err(|_| "Could not verify the installation check result.".into())
}
