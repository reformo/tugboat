use crate::{
    desktop::settings,
    environment,
    platform::brig::Brig,
    projects::{self, EnvironmentId, Project, Registry},
    storage::data_location,
};
use serde::Serialize;
use serde_json::Value;
use std::fs::Metadata;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use tauri::AppHandle;

mod display;
#[cfg(test)]
mod tests;

const INVALID: &str =
    "Brig could not review this Brigfile. Check the file and its project references.";
const CHANGED: &str = "The Brigfile changed. Review it again.";

#[derive(Serialize)]
pub(crate) struct Review {
    targets: Vec<String>,
    selected: String,
    text: String,
    refused: bool,
}

fn stamp(file: &Path) -> Result<(u64, u64, i64, i64), String> {
    let metadata: Metadata =
        std::fs::symlink_metadata(file).map_err(|_| "No readable Brigfile in this project.")?;
    if !metadata.is_file() || metadata.len() > 1_048_576 {
        return Err("Select a project with a regular Brigfile of at most 1 MiB.".into());
    }
    Ok((
        metadata.dev(),
        metadata.ino(),
        metadata.ctime(),
        metadata.ctime_nsec(),
    ))
}

fn review(brig: &Brig, project: &Project, requested: Option<&str>) -> Result<Review, String> {
    project.check_path()?;
    let file = project.path.join("Brigfile");
    let before = stamp(&file)?;
    let path = file.to_str().ok_or(INVALID)?;
    let query = |kind: &str, arguments: &[&str]| -> Result<Value, String> {
        let mut values = vec!["--json".to_owned()];
        values.extend(arguments.iter().map(|value| value.to_string()));
        values.extend(["-f".to_owned(), path.to_owned()]);
        let mut result = brig
            .json(&values, kind, Some(&project.path))
            .map_err(|_| INVALID)?;
        Ok(result["data"].take())
    };
    let list = query("TargetList", &["target", "ls"])?;
    let rows = list.as_array().ok_or(INVALID)?;
    let targets: Vec<_> = rows
        .iter()
        .map(|row| {
            row["name"]
                .as_str()
                .filter(|name| settings::valid_identifier(name))
                .map(str::to_owned)
                .ok_or(INVALID)
        })
        .collect::<Result<_, _>>()?;
    let default = rows
        .iter()
        .position(|row| row["default"] == true)
        .unwrap_or(0);
    let selected = requested.unwrap_or(targets.get(default).ok_or(INVALID)?);
    if !targets.iter().any(|name| name == selected) {
        return Err(CHANGED.into());
    }
    let config = query("Config", &["config", "--target", selected])?;
    let plan = query("Plan", &["plan", "--target", selected])?;
    project.check_path()?;
    if stamp(&file)? != before
        || config["path"] != path
        || config["target"]["name"] != selected
        || config["targets"] != list
        || plan["target"]["name"] != selected
        || plan["target"]["brigfile"] != path
        || plan["target"]["root"].as_str() != project.path.to_str()
        || plan["target"]["profile"] != config["target"]["profile"]
    {
        return Err(CHANGED.into());
    }
    Ok(Review {
        selected: selected.to_owned(),
        targets,
        text: display::summary(&plan)?,
        refused: !plan["refused"].is_null(),
    })
}

#[tauri::command]
pub(crate) async fn review_brigfile(
    app: AppHandle,
    identifier: String,
    environment_id: EnvironmentId,
    target: Option<String>,
) -> Result<Review, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let _operation = environment::EnvironmentOperation::begin(&identifier, &environment_id)?;
        let registry = Registry::load(&projects::file(&app)?)?;
        data_location::validate_project_records(&app, &registry)?;
        let project = registry.environment(&identifier, &environment_id)?;
        project.require_active()?;
        let mut brig = Brig::new(&settings::Settings::default())?;
        // The repository target supplies its own network posture and profile.
        brig.environment.remove("BRIG_NETWORK");
        review(&brig, &project, target.as_deref())
    })
    .await
    .map_err(|_| INVALID)?
}
