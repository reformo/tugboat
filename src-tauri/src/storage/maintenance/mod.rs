use crate::{
    agents::{AgentKind, SessionId},
    platform::{brig::Brig, command, runtime},
    projects::{Project, Registry},
    storage::data_location::{self, RecordsDirectory},
};
use serde::Serialize;
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use tauri::{AppHandle, State};

mod compact;
#[cfg(test)]
mod desktop_fixture;
mod guests;
mod hull;
mod installations;
mod review;
pub(crate) mod scan;

#[derive(Default)]
pub(crate) struct Maintenance(review::Reviews<Reviewed>);

struct Reviewed {
    scope: Scope,
    target: ReviewedTarget,
}

enum ReviewedTarget {
    Compact(compact::Target),
    Guest(guests::Target),
    Remove {
        project_id: String,
        environment_id: crate::projects::EnvironmentId,
        agent: AgentKind,
        target: installations::Target,
    },
}

#[derive(Serialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub(crate) enum Preview {
    RemoveGuest {
        token: SessionId,
        guest: guests::Guest,
    },
    CompactStore {
        token: SessionId,
        before: compact::Measurement,
    },
    RemoveInstallations {
        token: Option<SessionId>,
        project_name: String,
        agent: AgentKind,
        review: installations::Review,
    },
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub(crate) enum Outcome {
    RemoveGuest {
        sandbox: String,
    },
    CompactStore {
        before: compact::Measurement,
        after: compact::Measurement,
    },
    RemoveInstallations {
        result: installations::Outcome,
    },
}

#[tauri::command]
pub(crate) async fn storage_preview(
    app: AppHandle,
    state: State<'_, Maintenance>,
    request: SessionId,
    action: review::Action,
) -> Result<Preview, String> {
    let reviews = state.0.clone();
    reviews.prepare(request.clone())?;
    tauri::async_runtime::spawn_blocking(move || {
        let runtime = Runtime::resolve(&app)?;
        let scope = runtime.scope()?;
        match action {
            review::Action::RemoveGuest { sandbox, reference } => {
                let (target, guest, _) = guests::inspect(&runtime, &sandbox, reference.as_deref())?;
                let reviewed = Reviewed {
                    scope,
                    target: ReviewedTarget::Guest(target),
                };
                let token = reviews.publish(request, reviewed)?;
                Ok(Preview::RemoveGuest { token, guest })
            }
            review::Action::CompactStore => {
                let (target, before) = compact::inspect(&runtime)?;
                let reviewed = Reviewed {
                    scope,
                    target: ReviewedTarget::Compact(target),
                };
                let token = reviews.publish(request, reviewed)?;
                Ok(Preview::CompactStore { token, before })
            }
            review::Action::RemoveInstallations {
                project_id,
                environment_id,
                agent,
            } => {
                let (target, project_name, review) =
                    installations::inspect(&runtime, &project_id, &environment_id, agent)?;
                if review.candidates.is_empty() {
                    reviews.cancel(&request)?;
                    return Ok(Preview::RemoveInstallations {
                        token: None,
                        project_name,
                        agent,
                        review,
                    });
                }
                let reviewed = Reviewed {
                    scope,
                    target: ReviewedTarget::Remove {
                        project_id,
                        environment_id,
                        agent,
                        target,
                    },
                };
                let token = reviews.publish(request, reviewed)?;
                Ok(Preview::RemoveInstallations {
                    token: Some(token),
                    project_name,
                    agent,
                    review,
                })
            }
        }
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn cancel_storage_preview(
    state: State<'_, Maintenance>,
    request: SessionId,
) -> Result<(), String> {
    state.0.cancel(&request)
}

#[tauri::command]
pub(crate) async fn storage_apply(
    app: AppHandle,
    state: State<'_, Maintenance>,
    token: SessionId,
) -> Result<Outcome, String> {
    let (reviewed, applying) = state.0.apply(&token)?;
    tauri::async_runtime::spawn_blocking(move || {
        let _applying = applying;
        let _store = crate::environment::StoreMaintenance::begin()?;
        let runtime = Runtime::resolve(&app)?;
        if runtime.scope()? != reviewed.scope {
            return Err("The runtime or records folder changed. Review storage again.".into());
        }
        match reviewed.target {
            ReviewedTarget::Guest(target) => {
                let sandbox = guests::apply(&runtime, &target)?;
                Ok(Outcome::RemoveGuest { sandbox })
            }
            ReviewedTarget::Compact(target) => {
                let (before, after) = compact::apply(&runtime, &target)?;
                Ok(Outcome::CompactStore { before, after })
            }
            ReviewedTarget::Remove {
                project_id,
                environment_id,
                agent,
                target,
            } => {
                let result =
                    installations::apply(&runtime, &project_id, &environment_id, agent, &target)?;
                Ok(Outcome::RemoveInstallations { result })
            }
        }
    })
    .await
    .map_err(|error| error.to_string())?
}

struct Runtime {
    records: RecordsDirectory,
    brig: Brig,
}

impl Runtime {
    fn resolve(app: &AppHandle) -> Result<Self, String> {
        let records = data_location::records_directory(app)?;
        let brig = Brig {
            executable: runtime::tool("brig").ok_or("Bundled Brig is unavailable.")?,
            environment: command::brig_environment(),
        };
        Ok(Self { records, brig })
    }

    fn projects(&self) -> Result<Vec<Project>, String> {
        self.records.verify()?;
        let file = self.records.path().join("projects.json");
        let registry = match read_file(&file, 8 * 1024 * 1024)? {
            Some(bytes) => Registry::from_inventory(&bytes)?,
            None => Registry::default(),
        };
        let projects = registry.project_views()?;
        if projects.len() > 512 {
            return Err("The project registry exceeds the storage scan limit.".into());
        }
        Ok(projects)
    }

    fn project_home(&self, project: &Project) -> Result<PathBuf, String> {
        if !crate::environment::managed_profile::shared(project) {
            return Err("This project does not use a Tugboat guest home.".into());
        }
        let home = self.brig.shared_project_home(project)?;
        if overlaps(&home, &project.path) || overlaps(&home, self.records.path()) {
            return Err("The guest home overlaps protected storage.".into());
        }
        Ok(home)
    }
}

fn overlaps(left: &Path, right: &Path) -> bool {
    left.starts_with(right) || right.starts_with(left)
}

fn checked_metadata(path: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(info) if !info.is_symlink() && fs::canonicalize(path)? == path => Ok(Some(info)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let parent = path.parent().ok_or(error)?;
            if checked_metadata(parent)?.is_some_and(|info| !info.is_dir()) {
                return Err(io::Error::other("A storage parent is not a directory."));
            }
            Ok(None)
        }
        Err(error) => Err(error),
        Ok(_) => Err(io::Error::other(
            "A storage path contains a symbolic link or alias.",
        )),
    }
}

fn read_file(path: &Path, limit: u64) -> Result<Option<Vec<u8>>, String> {
    let Some(info) = checked_metadata(path).map_err(|error| error.to_string())? else {
        return Ok(None);
    };
    if !info.is_file() || info.nlink() != 1 || info.len() > limit {
        return Err("The storage record is not a bounded regular file.".into());
    }
    let input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| error.to_string())?;
    let actual = input.metadata().map_err(|error| error.to_string())?;
    if !actual.is_file() || actual.dev() != info.dev() || actual.ino() != info.ino() {
        return Err("The storage record changed during the scan.".into());
    }
    let mut bytes = Vec::new();
    input
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > limit {
        return Err("The storage record exceeds the scan limit.".into());
    }
    Ok(Some(bytes))
}

fn allocation(info: &Metadata) -> Option<u64> {
    info.blocks().checked_mul(512)
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Identity {
    device: u64,
    inode: u64,
    created: std::time::SystemTime,
}

impl Identity {
    fn read(info: &Metadata) -> Result<Self, String> {
        Ok(Self {
            device: info.dev(),
            inode: info.ino(),
            created: info
                .created()
                .map_err(|_| "The storage creation time is unavailable.")?,
        })
    }

    fn directory(path: &Path) -> Result<Self, String> {
        let info = checked_metadata(path)
            .map_err(|error| error.to_string())?
            .filter(Metadata::is_dir)
            .ok_or("The reviewed storage directory is unavailable.")?;
        Self::read(&info)
    }
}

#[derive(PartialEq, Eq)]
struct Scope {
    records_id: String,
    records: Identity,
    state_path: PathBuf,
    state: Option<Identity>,
    runtime_home: PathBuf,
    home: Identity,
}

impl Runtime {
    fn scope(&self) -> Result<Scope, String> {
        self.records.verify()?;
        let home = self.brig.runtime_home()?;
        let state_path = self.brig.state_directory()?;
        let state = checked_metadata(&state_path)
            .map_err(|error| error.to_string())?
            .map(|info| {
                if !info.is_dir() {
                    return Err("The Brig state path is not a directory.".into());
                }
                Identity::read(&info)
            })
            .transpose()?;
        Ok(Scope {
            records_id: self.records.id().into(),
            records: Identity::directory(self.records.path())?,
            runtime_home: home.into(),
            home: Identity::directory(home)?,
            state_path,
            state,
        })
    }
}

fn require_guest_terminals_idle(project: Option<&Project>) -> Result<(), String> {
    crate::terminal::with_active_update_sessions(|sessions| {
        if sessions.iter().any(|session| match project {
            Some(project) => session.stops_with_environment(&project.id, &project.environment_id),
            None => session.environment_id.as_ref().is_some_and(|environment| {
                session.stops_with_environment(&session.project_id, environment)
            }),
        }) {
            return Err("A guest terminal is active. Close it and retry.".into());
        }
        Ok(())
    })?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::SessionId;

    #[test]
    fn replacing_a_reviewed_directory_cannot_reuse_its_identity() {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(SessionId::generate().unwrap().argument());
        fs::create_dir(&root).unwrap();
        let original = root.join("original");
        let moved = root.join("moved");
        fs::create_dir(&original).unwrap();
        let identity = Identity::directory(&original).unwrap();
        fs::rename(&original, &moved).unwrap();
        fs::create_dir(&original).unwrap();
        assert_ne!(Identity::directory(&original).unwrap(), identity);
        assert_eq!(Identity::directory(&moved).unwrap(), identity);
        fs::remove_dir_all(&root).unwrap();
    }
}

fn open_directory(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
}
