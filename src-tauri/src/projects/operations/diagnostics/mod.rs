use super::{gateway_logs, inventory::SandboxInventory, verify_target};
use crate::{
    desktop::settings,
    environment,
    platform::brig::{self, Brig},
    projects::{self, EnvironmentId, Project, Registry},
    storage,
};
use serde::Serialize;
use std::sync::Mutex;
use tauri::{AppHandle, Manager, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

mod report;
#[cfg(test)]
mod tests;

const FAILED: &str = "Could not verify the project diagnostics. Check the environment and retry.";
const STALE: &str = "Review the support report again before saving.";

#[derive(Clone, Serialize)]
pub(crate) struct Preview {
    text: String,
    fingerprint: String,
}

#[derive(Default)]
pub(crate) struct Review(Mutex<Option<Preview>>);

fn selected(
    app: &AppHandle,
    identifier: &str,
    environment_id: &EnvironmentId,
) -> Result<Project, String> {
    let registry = Registry::load(&projects::file(app)?)?;
    storage::data_location::validate_project_records(app, &registry)?;
    let project = registry.environment(identifier, environment_id)?;
    project.require_active()?;
    project.check_path()?;
    Ok(project)
}

fn fingerprint(project: &Project, text: &str) -> Result<String, String> {
    brig::fingerprint(&serde_json::json!([
        project.id,
        project.environment_id,
        project.reference(),
        project.path,
        text
    ]))
}

fn collect(brig: Brig, project: &Project) -> Result<Preview, String> {
    let inventory = SandboxInventory::read(&brig)?;
    let sandbox = format!("brig-{}-{}", project.profile, project.label);
    let home = brig.shared_project_home(project)?;
    let row = inventory.selected(project, &sandbox, &home)?;
    let mut text = format!(
        "Tugboat {} · Brig {} · Hull / hvi · {} / {}\nProject session {}\n\nLast boot\n",
        env!("CARGO_PKG_VERSION"),
        crate::platform::host::SUPPORTED_BRIG_VERSION,
        std::env::consts::OS,
        std::env::consts::ARCH,
        project.reference()
    );
    if let Some(row) = row {
        let info = verify_target(&brig, project)?;
        if info["data"]["sandbox"] != sandbox {
            return Err(FAILED.into());
        }
        text.push_str(&report::boot(row, project)?);
        text.push_str("\n\nGateway summary\n");
        text.push_str(&report::gateway(gateway_logs::read_registered(
            brig, project,
        )));
    } else {
        text.push_str("No guest or boot record is available.");
    }
    Ok(Preview {
        fingerprint: fingerprint(project, &text)?,
        text,
    })
}

#[tauri::command]
pub(crate) async fn project_diagnostics(
    app: AppHandle,
    identifier: String,
    environment_id: EnvironmentId,
) -> Result<Preview, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let _operation = environment::EnvironmentOperation::begin(&identifier, &environment_id)?;
        let project = selected(&app, &identifier, &environment_id)?;
        let settings = project.settings(settings::load(&settings::file(&app)?)?)?;
        let brig = environment::brig_for_project(&app, &project, &settings)?;
        let preview = collect(brig, &project).map_err(|_| FAILED)?;
        *app.state::<Review>().0.lock().map_err(|_| FAILED)? = Some(preview.clone());
        Ok::<_, String>(preview)
    })
    .await
    .map_err(|_| FAILED)?
    .map_err(|_| FAILED.into())
}

fn export(
    review: &Review,
    project: &Project,
    expected: &str,
    path: &std::path::Path,
) -> Result<(), String> {
    let current = review.0.lock().map_err(|_| STALE)?;
    let preview = current.as_ref().ok_or(STALE)?;
    if expected != preview.fingerprint || fingerprint(project, &preview.text)? != expected {
        return Err(STALE.into());
    }
    storage::write_bytes_existing(path, preview.text.as_bytes())
        .map_err(|_| "Could not save the report. Choose another destination.".into())
}

#[tauri::command]
pub(crate) async fn save_support_report(
    window: WebviewWindow,
    identifier: String,
    environment_id: EnvironmentId,
    fingerprint: String,
) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let app = window.app_handle();
        let destination = app
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("Export support report")
            .set_file_name("tugboat-support.txt")
            .blocking_save_file();
        let Some(file) = destination else {
            return Ok(false);
        };
        let path = file.into_path().map_err(|_| "Select a local file.")?;
        let _operation = environment::EnvironmentOperation::begin(&identifier, &environment_id)?;
        let project = selected(app, &identifier, &environment_id).map_err(|_| STALE)?;
        export(&app.state::<Review>(), &project, &fingerprint, &path)?;
        Ok(true)
    })
    .await
    .map_err(|_| FAILED)?
}
