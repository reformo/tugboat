use crate::{
    desktop::settings,
    environment,
    platform::brig::Brig,
    projects::{self, EnvironmentId, Project, Projects, Registry},
    storage,
};
use serde::{Deserialize, Serialize};
use std::path::Path;
use tauri::{AppHandle, Manager};

mod runtime;
mod state;
#[cfg(test)]
pub(super) mod tests;
pub(super) use runtime::verify_sandbox;
pub use state::Mapping;
pub(crate) use state::{validate_plan_ports, Approval, Approvals};
use state::{Observed, Phase};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    Read,
    Publish,
    Close,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Status {
    Publishing,
    GuestStopped,
    MappingUnavailable,
    WaitingForServer,
    Ready,
    Closing,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
    project_id: String,
    previews: Vec<Preview>,
}

#[derive(Debug, Serialize)]
struct Preview {
    status: Status,
    mapping: Mapping,
}

#[tauri::command]
pub async fn project_preview(
    app: AppHandle,
    identifier: String,
    environment_id: EnvironmentId,
    action: Action,
    mapping: Option<Mapping>,
) -> Result<View, String> {
    tauri::async_runtime::spawn_blocking(move || {
        with_project(
            &app,
            &identifier,
            &environment_id,
            |registry, file, project, settings, brig| {
                change(registry, file, project, settings, brig, action, mapping)
            },
        )
    })
    .await
    .map_err(|error| error.to_string())?
}

fn with_project<T>(
    app: &AppHandle,
    identifier: &str,
    environment_id: &EnvironmentId,
    operation: impl FnOnce(
        &mut Registry,
        &Path,
        &Project,
        &settings::Settings,
        &Brig,
    ) -> Result<T, String>,
) -> Result<T, String> {
    let state = app.state::<Projects>();
    let _projects = state.0.lock().map_err(|error| error.to_string())?;
    let file = projects::file(app)?;
    let _registry = storage::lock(&file)?;
    let mut registry = Registry::load(&file)?;
    storage::data_location::validate_project_records(app, &registry)?;
    let target = registry.environment(identifier, environment_id)?;
    let _operation = environment::EnvironmentOperation::begin(identifier, &target.environment_id)?;
    target.require_active()?;
    target.check_path()?;
    let settings = target.settings(settings::load(&settings::file(app)?)?)?;
    let brig = environment::brig_for_project(app, &target, &settings)?;
    operation(&mut registry, &file, &target, &settings, &brig)
}

fn change(
    registry: &mut Registry,
    file: &Path,
    project: &Project,
    settings: &settings::Settings,
    brig: &Brig,
    action: Action,
    mapping: Option<Mapping>,
) -> Result<View, String> {
    let mut approvals = project.preview.clone().unwrap_or_default();
    let inspect = |items: &Approvals| runtime::inspect(brig, project, settings, items);
    let mut snapshot = inspect(&approvals)?;
    match action {
        Action::Read => {}
        Action::Publish => {
            let mapping = mapping.ok_or("Choose host and guest ports first.")?;
            mapping.validate()?;
            snapshot.require_publishable()?;
            if reserve(registry, project, mapping, &mut approvals, &snapshot)? {
                save(registry, file, &project.id, &approvals)?;
                runtime::publish(brig, project, mapping)?;
                snapshot = inspect(&approvals)?;
                if !snapshot.ports.contains_key(&mapping.host_port) {
                    return Err(
                        "Brig did not confirm the preview port. Retry the publication.".into(),
                    );
                }
            }
        }
        Action::Close => {
            let mapping = mapping.ok_or("Select the preview to close.")?;
            let approval = approvals
                .0
                .iter_mut()
                .find(|item| item.mapping == mapping)
                .ok_or("The approved preview has changed. Check it again.")?;
            approval.phase = Phase::Closing;
            save(registry, file, &project.id, &approvals)?;
            if snapshot.ports.contains_key(&mapping.host_port) {
                runtime::unpublish(brig, project, mapping)?;
                snapshot = inspect(&approvals)?;
                if snapshot.ports.contains_key(&mapping.host_port) {
                    return Err("Brig still reports the preview port. Retry closing it.".into());
                }
            }
        }
    }
    reconcile(&mut approvals, &snapshot);
    if registry.record(&project.id)?.preview.as_ref() != saved(&approvals) {
        save(registry, file, &project.id, &approvals)?;
    }
    let previews = approvals
        .0
        .iter()
        .map(|approval| view(approval, &snapshot))
        .collect();
    Ok(View {
        project_id: project.id.clone(),
        previews,
    })
}

fn reserve(
    registry: &Registry,
    project: &Project,
    mapping: Mapping,
    approvals: &mut Approvals,
    snapshot: &runtime::Snapshot,
) -> Result<bool, String> {
    if registry.projects.iter().any(|sibling| {
        sibling.id != project.id
            && sibling
                .preview
                .as_ref()
                .is_some_and(|ports| ports.find(mapping.host_port).is_some())
    }) {
        return Err("The Mac port is approved for another project.".into());
    }
    if let Some(item) = approvals.find(mapping.host_port) {
        if item.mapping != mapping || item.phase == Phase::Closing {
            return Err("Close the existing preview on this Mac port first.".into());
        }
        if snapshot.ports.contains_key(&mapping.host_port) {
            return Ok(false);
        }
    }
    runtime::require_free_port(mapping)?;
    approvals.0.retain(|item| item.mapping != mapping);
    approvals.0.push(Approval::new(project, mapping));
    Ok(true)
}

fn reconcile(approvals: &mut Approvals, snapshot: &runtime::Snapshot) {
    approvals.0.retain_mut(|item| {
        let present = snapshot.ports.contains_key(&item.mapping.host_port);
        if present && item.phase == Phase::Publishing {
            item.phase = Phase::Published;
        }
        present || item.phase != Phase::Closing
    });
}

fn saved(approvals: &Approvals) -> Option<&Approvals> {
    (!approvals.0.is_empty()).then_some(approvals)
}

fn save(
    registry: &mut Registry,
    file: &Path,
    project: &str,
    approvals: &Approvals,
) -> Result<(), String> {
    registry
        .projects
        .iter_mut()
        .find(|record| record.id == project)
        .ok_or("Project not found.")?
        .preview = saved(approvals).cloned();
    registry.validate()?;
    storage::write(file, registry)
}

fn view(approval: &Approval, snapshot: &runtime::Snapshot) -> Preview {
    let mapping = approval.mapping;
    let observed = snapshot.ports.get(&mapping.host_port);
    let status = match approval.phase {
        Phase::Closing => Status::Closing,
        Phase::Publishing => Status::Publishing,
        Phase::Published if observed == Some(&Observed::Recorded) && !snapshot.running => {
            Status::GuestStopped
        }
        Phase::Published if observed != Some(&Observed::Live) => Status::MappingUnavailable,
        Phase::Published if runtime::server_responds(mapping) => Status::Ready,
        Phase::Published => Status::WaitingForServer,
    };
    Preview { status, mapping }
}

#[tauri::command]
pub async fn open_project_preview(
    app: AppHandle,
    identifier: String,
    environment_id: EnvironmentId,
    mapping: Mapping,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        with_project(
            &app,
            &identifier,
            &environment_id,
            |_, _, project, settings, brig| {
                open_verified(
                    brig,
                    project,
                    settings,
                    mapping,
                    runtime::server_responds,
                    runtime::open,
                )
            },
        )
    })
    .await
    .map_err(|error| error.to_string())?
}

fn open_verified(
    brig: &Brig,
    project: &Project,
    settings: &settings::Settings,
    mapping: Mapping,
    server_responds: impl FnOnce(Mapping) -> bool,
    launch: impl FnOnce(Mapping) -> Result<(), String>,
) -> Result<(), String> {
    mapping.validate()?;
    let approvals = project.preview.as_ref().ok_or("The preview is closed.")?;
    if !approvals
        .find(mapping.host_port)
        .is_some_and(|approval| approval.phase == Phase::Published && approval.mapping == mapping)
    {
        return Err("The approved preview has changed. Check it again.".into());
    }
    let snapshot = runtime::inspect(brig, project, settings, approvals)?;
    snapshot.require_publishable()?;
    if snapshot.ports.get(&mapping.host_port) != Some(&Observed::Live) {
        return Err(
            "The approved port is unavailable. Check the project environment and retry.".into(),
        );
    }
    if !server_responds(mapping) {
        return Err("The port is published. Start the guest web server and try again.".into());
    }
    launch(mapping)
}
