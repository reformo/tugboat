use crate::projects::EnvironmentId;
use std::collections::{HashMap, HashSet};
use std::sync::{mpsc, Condvar, Mutex, OnceLock};
use std::time::Duration;

type EnvironmentScope = (String, EnvironmentId);
static ACTIVE: OnceLock<Mutex<Operations>> = OnceLock::new();
static IDLE: Condvar = Condvar::new();

#[derive(Default)]
struct Operations {
    environments: HashSet<EnvironmentScope>,
    store: StoreUse,
}

#[derive(Default)]
enum StoreUse {
    #[default]
    Idle,
    InUse(usize),
    Maintaining,
}

impl Operations {
    fn begin_maintenance(&mut self) -> Result<(), String> {
        if !self.environments.is_empty() || !matches!(self.store, StoreUse::Idle) {
            return Err("A project operation is still using storage. Wait and retry.".into());
        }
        self.store = StoreUse::Maintaining;
        Ok(())
    }

    fn allow_environment(&self) -> Result<(), String> {
        if matches!(self.store, StoreUse::Maintaining) {
            return Err("Storage maintenance is in progress. Wait and retry.".into());
        }
        Ok(())
    }

    fn busy(&self) -> bool {
        !self.environments.is_empty() || !matches!(self.store, StoreUse::Idle)
    }
}

fn active() -> &'static Mutex<Operations> {
    ACTIVE.get_or_init(Default::default)
}

pub(crate) struct StoreMaintenance {
    _lifecycle: crate::desktop::lifecycle::StorageMaintenance,
}

impl StoreMaintenance {
    pub(crate) fn begin() -> Result<Self, String> {
        let mut operations = active().lock().map_err(|error| error.to_string())?;
        let lifecycle = crate::desktop::lifecycle::StorageMaintenance::begin()?;
        operations.begin_maintenance()?;
        Ok(Self { _lifecycle: lifecycle })
    }
}

impl Drop for StoreMaintenance {
    fn drop(&mut self) {
        active().lock().unwrap_or_else(|error| error.into_inner()).store = StoreUse::Idle;
        IDLE.notify_all();
    }
}

pub(crate) struct StoreUser(());

impl StoreUser {
    pub(crate) fn begin() -> Result<Self, String> {
        let mut operations = active().lock().map_err(|error| error.to_string())?;
        if crate::desktop::lifecycle::is_closing() {
            return Err("The app is closing.".into());
        }
        operations.allow_environment()?;
        operations.store = match operations.store {
            StoreUse::InUse(count) => StoreUse::InUse(count + 1),
            _ => StoreUse::InUse(1),
        };
        Ok(Self(()))
    }
}

impl Drop for StoreUser {
    fn drop(&mut self) {
        let mut operations = active().lock().unwrap_or_else(|error| error.into_inner());
        operations.store = match operations.store {
            StoreUse::InUse(count) if count > 1 => StoreUse::InUse(count - 1),
            _ => StoreUse::Idle,
        };
        IDLE.notify_all();
    }
}

pub(crate) struct EnvironmentOperation(EnvironmentScope);

impl EnvironmentOperation {
    pub fn begin(project_id: &str, environment_id: &EnvironmentId) -> Result<Self, String> {
        let scope = (project_id.to_owned(), environment_id.clone());
        let mut operations = active().lock().map_err(|error| error.to_string())?;
        if crate::desktop::lifecycle::is_closing() {
            return Err("The app is closing.".into());
        }
        operations.allow_environment()?;
        if !operations.environments.insert(scope.clone()) {
            return Err(
                "This environment operation is already in progress. Wait and retry.".into(),
            );
        }
        Ok(Self(scope))
    }

    pub fn pending(project_id: &str, environment_id: &EnvironmentId) -> bool {
        active()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .environments
            .contains(&(project_id.to_owned(), environment_id.clone()))
    }

    pub(crate) fn wait_for_idle(timeout: Duration) -> Result<(), String> {
        let operations = active().lock().map_err(|error| error.to_string())?;
        let (operations, _) = IDLE
            .wait_timeout_while(operations, timeout, |active| active.busy())
            .map_err(|error| error.to_string())?;
        if operations.busy() {
            return Err(
                "A project environment operation is still in progress. Retry closing the app."
                    .into(),
            );
        }
        Ok(())
    }
}

impl Drop for EnvironmentOperation {
    fn drop(&mut self) {
        active()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .environments
            .remove(&self.0);
        IDLE.notify_all();
    }
}

type PreparationResult = Result<u64, String>;

struct Starting {
    fingerprint: String,
    waiting: Vec<mpsc::Sender<PreparationResult>>,
}

fn preparations() -> &'static Mutex<HashMap<EnvironmentScope, Starting>> {
    static PREPARATIONS: OnceLock<Mutex<HashMap<EnvironmentScope, Starting>>> = OnceLock::new();
    PREPARATIONS.get_or_init(Default::default)
}

pub(super) enum SharedPreparation {
    Start(PreparationRun),
    Join(mpsc::Receiver<PreparationResult>),
}

impl SharedPreparation {
    pub(super) fn begin(
        project: &str,
        environment: &EnvironmentId,
        fingerprint: &str,
    ) -> Result<Self, String> {
        let scope = (project.to_owned(), environment.clone());
        let mut active = preparations().lock().map_err(|error| error.to_string())?;
        if let Some(starting) = active.get_mut(&scope) {
            if starting.fingerprint != fingerprint {
                return Err("A different project plan is preparing. Review its result before starting this plan.".into());
            }
            let (sender, receiver) = mpsc::channel();
            starting.waiting.push(sender);
            return Ok(Self::Join(receiver));
        }
        let operation = EnvironmentOperation::begin(project, environment)?;
        active.insert(
            scope.clone(),
            Starting {
                fingerprint: fingerprint.into(),
                waiting: Vec::new(),
            },
        );
        Ok(Self::Start(PreparationRun {
            scope,
            operation: Some(operation),
        }))
    }
}

pub(super) struct PreparationRun {
    scope: EnvironmentScope,
    operation: Option<EnvironmentOperation>,
}

impl PreparationRun {
    pub(super) fn finish(mut self, result: PreparationResult) -> PreparationResult {
        self.release(&result);
        result
    }

    fn release(&mut self, result: &PreparationResult) {
        let Some(operation) = self.operation.take() else {
            return;
        };
        let mut active = preparations()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let starting = active.remove(&self.scope);
        drop(operation);
        if let Some(starting) = starting {
            for sender in starting.waiting {
                let _ = sender.send(result.clone());
            }
        }
    }
}

impl Drop for PreparationRun {
    fn drop(&mut self) {
        self.release(&Err(
            "Project preparation was interrupted. Try again.".into()
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_maintenance_excludes_pending_launches_agent_updates_and_other_applies() {
        let mut operations = Operations::default();
        let scope = ("project".into(), EnvironmentId::for_project("project"));
        operations.environments.insert(scope.clone());
        assert!(operations.begin_maintenance().is_err());
        operations.environments.remove(&scope);
        operations.store = StoreUse::InUse(2);
        assert!(operations.begin_maintenance().is_err());
        operations.store = StoreUse::Idle;
        operations.begin_maintenance().unwrap();
        assert!(operations.busy());
        assert!(operations.allow_environment().is_err());
        assert!(operations.begin_maintenance().is_err());
        operations.store = StoreUse::Idle;
        assert!(operations.allow_environment().is_ok());
    }
    #[test]
    fn unpublished_starts_and_stops_share_admission_until_the_operation_returns() {
        let project = "gate-test";
        let id = EnvironmentId::for_project(project);
        let operation = EnvironmentOperation::begin(project, &id).unwrap();
        assert!(EnvironmentOperation::pending(project, &id));
        assert!(EnvironmentOperation::begin(project, &id).is_err());
        let other = EnvironmentId::for_project("gate-other");
        let other_project = EnvironmentOperation::begin("gate-other", &other).unwrap();
        drop(operation);
        assert!(!EnvironmentOperation::pending(project, &id));
        assert!(EnvironmentOperation::pending("gate-other", &other));
        assert!(EnvironmentOperation::begin(project, &id).is_ok());
        drop(other_project);
    }

    #[test]
    fn matching_preparations_join_before_the_terminal_exists() {
        let project = "delayed-shared-preparation";
        let environment = EnvironmentId::for_project(project);
        for result in [Ok(42), Err("Synthetic package failure".into())] {
            let SharedPreparation::Start(owner) =
                SharedPreparation::begin(project, &environment, "checked").unwrap()
            else {
                panic!("The first request must own the preparation");
            };
            let SharedPreparation::Join(waiter) =
                SharedPreparation::begin(project, &environment, "checked").unwrap()
            else {
                panic!("The second request must wait for the original preparation");
            };
            assert_eq!(waiter.try_recv(), Err(mpsc::TryRecvError::Empty));
            assert!(SharedPreparation::begin(project, &environment, "conflicting").is_err());
            assert!(EnvironmentOperation::begin(project, &environment).is_err());
            assert_eq!(owner.finish(result.clone()), result);
            assert_eq!(waiter.recv().unwrap(), result);
            assert!(!EnvironmentOperation::pending(project, &environment));
        }
        let SharedPreparation::Start(owner) =
            SharedPreparation::begin(project, &environment, "checked").unwrap()
        else {
            panic!()
        };
        let SharedPreparation::Join(waiter) =
            SharedPreparation::begin(project, &environment, "checked").unwrap()
        else {
            panic!()
        };
        drop(owner);
        assert!(waiter.recv().unwrap().unwrap_err().contains("interrupted"));
    }
}
