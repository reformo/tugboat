use super::{allocation, checked_metadata, guests, hull, Runtime};
use crate::{agents::SessionId, projects::EnvironmentId};
use serde::Serialize;
use std::{
    collections::HashSet,
    fs,
    os::unix::fs::MetadataExt,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, State};

const SCAN_LIMIT: usize = 200_000;
const DEPTH_LIMIT: usize = 32;
const SCAN_TIME: Duration = Duration::from_secs(12);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Coverage {
    Complete,
    Partial,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(super) struct Amount {
    status: Coverage,
    bytes: Option<u64>,
}

impl Amount {
    fn measured(bytes: u64) -> Self {
        Self {
            status: Coverage::Complete,
            bytes: Some(bytes),
        }
    }

    fn unknown() -> Self {
        Self {
            status: Coverage::Unknown,
            bytes: None,
        }
    }

    fn observed(bytes: Option<u64>) -> Self {
        bytes.map_or_else(Self::unknown, Self::measured)
    }

    fn include(&mut self, next: Self) {
        if let Some(bytes) = self
            .bytes
            .zip(next.bytes)
            .and_then(|(total, size)| total.checked_add(size))
        {
            self.bytes = Some(bytes);
        } else {
            self.status = Coverage::Partial;
        }
        if next.status != Coverage::Complete {
            self.status = Coverage::Partial;
        }
    }
}

const CATEGORIES: [&str; 5] = ["codex", "claude", "goBuild", "npm", "playwright"];

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectUsage {
    project_id: String,
    environment_id: EnvironmentId,
    name: String,
    home: Amount,
    breakdown: Vec<(&'static str, Amount)>,
    writable_layer: Amount,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Inventory {
    runtime: &'static str,
    volume: Option<String>,
    host_free: Amount,
    scanned_at: String,
    store: hull::Availability,
    store_note: Option<String>,
    store_allocation: Amount,
    store_internal: Amount,
    homes: Amount,
    package_cache: Amount,
    guests: Vec<guests::Guest>,
    guest_note: Option<String>,
    projects: Vec<ProjectUsage>,
}

struct Walk<'a> {
    remaining: usize,
    deadline: Instant,
    cancel: &'a AtomicBool,
    seen: HashSet<(u64, u64)>,
}

impl<'a> Walk<'a> {
    fn new(cancel: &'a AtomicBool) -> Self {
        Self {
            remaining: SCAN_LIMIT,
            deadline: Instant::now() + SCAN_TIME,
            cancel,
            seen: HashSet::new(),
        }
    }

    fn check(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Acquire) {
            return Err("Storage scan canceled.".into());
        }
        Ok(())
    }

    fn root(&mut self, path: &Path, device: u64) -> Result<Totals, String> {
        let mut totals = Totals::new();
        match checked_metadata(path) {
            Ok(None) => {}
            Ok(Some(info)) if info.is_dir() && info.dev() == device => {
                self.visit(path, path, device, 0, &mut totals)?;
            }
            _ => return Ok(Totals::unknown()),
        }
        Ok(totals)
    }

    fn visit(
        &mut self,
        root: &Path,
        path: &Path,
        device: u64,
        depth: usize,
        totals: &mut Totals,
    ) -> Result<(), String> {
        self.check()?;
        if self.remaining == 0 || depth > DEPTH_LIMIT || Instant::now() >= self.deadline {
            totals.partial();
            return Ok(());
        }
        self.remaining -= 1;
        let Ok(info) = fs::symlink_metadata(path) else {
            totals.partial();
            return Ok(());
        };
        if info.is_symlink() {
            return Ok(());
        }
        if info.dev() != device || !(info.is_dir() || info.is_file()) {
            totals.partial();
            return Ok(());
        }
        if !self.seen.insert((info.dev(), info.ino())) {
            return Ok(());
        }
        totals.include(path.strip_prefix(root).unwrap_or(path), allocation(&info));
        if info.is_dir() {
            self.children(root, path, device, depth, totals)?;
        }
        Ok(())
    }

    fn children(
        &mut self,
        root: &Path,
        path: &Path,
        device: u64,
        depth: usize,
        totals: &mut Totals,
    ) -> Result<(), String> {
        // Recheck the parent before opening it. A path that changes during a scan
        // cannot authorize any later action.
        let Ok(Some(metadata)) = checked_metadata(path) else {
            totals.partial();
            return Ok(());
        };
        let Ok(children) = fs::read_dir(path) else {
            totals.partial();
            return Ok(());
        };
        if !metadata.is_dir() || metadata.dev() != device {
            totals.partial();
            return Ok(());
        }
        for child in children {
            if self.remaining == 0 || Instant::now() >= self.deadline {
                totals.partial();
                break;
            }
            match child {
                Ok(child) => self.visit(root, &child.path(), device, depth + 1, totals)?,
                Err(_) => {
                    totals.partial();
                    break;
                }
            }
        }
        Ok(())
    }
}

struct Totals {
    all: Amount,
    parts: [Amount; CATEGORIES.len()],
}

impl Totals {
    fn new() -> Self {
        Self {
            all: Amount::measured(0),
            parts: [Amount::measured(0); CATEGORIES.len()],
        }
    }

    fn unknown() -> Self {
        Self {
            all: Amount::unknown(),
            parts: [Amount::unknown(); CATEGORIES.len()],
        }
    }

    fn include(&mut self, relative: &Path, bytes: Option<u64>) {
        let amount = Amount::observed(bytes);
        self.all.include(amount);
        if let Some(category) = category(relative) {
            self.parts[category].include(amount);
        }
    }

    fn partial(&mut self) {
        self.all.status = Coverage::Partial;
        for amount in &mut self.parts {
            amount.status = Coverage::Partial;
        }
    }
}

fn category(path: &Path) -> Option<usize> {
    let root = path.iter().next()?.to_str()?;
    if root.starts_with(".tugboat-codex-") {
        return Some(0);
    }
    if root.starts_with(".tugboat-claude-") {
        return Some(1);
    }
    [".cache/go-build", ".npm/_cacache", ".cache/ms-playwright"]
        .iter()
        .position(|prefix| path.starts_with(prefix))
        .map(|index| index + 2)
}

pub(super) fn inventory(runtime: &Runtime, cancel: &AtomicBool) -> Result<Inventory, String> {
    let mut walk = Walk::new(cancel);
    walk.check()?;
    let home = runtime.brig.runtime_home()?;
    let volume_root = home
        .ancestors()
        .find(|path| matches!(checked_metadata(path), Ok(Some(info)) if info.is_dir()))
        .ok_or("The runtime volume is unavailable.")?;
    let volume = hull::volume(volume_root);
    let store = hull::Store::resolve(runtime)?;
    let observation = store.observe(runtime, cancel);
    let (availability, store_note, backing, mounted_device) = match observation {
        Ok(found) => {
            let allocated = found.image.as_ref().and_then(allocation);
            let measured = if found.availability == hull::Availability::Missing {
                Amount::measured(0)
            } else {
                Amount::observed(allocated)
            };
            let mounted = found
                .mount
                .as_ref()
                .filter(|_| found.availability == hull::Availability::Attached)
                .map(MetadataExt::dev);
            (found.availability, None, measured, mounted)
        }
        Err(error) => (
            hull::Availability::Unknown,
            Some(error),
            Amount::observed(
                checked_metadata(&store.image)
                    .ok()
                    .flatten()
                    .filter(|info| info.is_file())
                    .as_ref()
                    .and_then(allocation),
            ),
            None,
        ),
    };
    let internal = mounted_device.and_then(|_| hull::volume(&store.mount).map(|(_, used, _)| used));
    let state = runtime.brig.state_directory()?;
    let state_device = match checked_metadata(&state) {
        Ok(Some(info)) if info.is_dir() => Some(info.dev()),
        Ok(None) => checked_metadata(volume_root)
            .ok()
            .flatten()
            .map(|info| info.dev()),
        _ => None,
    };
    let registered = runtime.projects()?;
    let sessions = guests::sessions(&state);
    let (guests, guest_note) = match sessions
        .as_ref()
        .map_err(Clone::clone)
        .and_then(|index| guests::list(&store, mounted_device, index, &registered, cancel))
    {
        Ok(rows) => (rows, None),
        Err(error) => (Vec::new(), Some(error)),
    };
    let mut projects = Vec::new();
    let mut homes = Amount::measured(0);
    for project in registered {
        walk.check()?;
        let home = runtime.project_home(&project).ok();
        let totals = match (home.as_ref(), state_device) {
            (Some(path), Some(device)) => walk.root(path, device)?,
            _ => Totals::unknown(),
        };
        homes.include(totals.all);
        let upper = mounted_device.and_then(|device| {
            store.upper(&project, home.as_deref()?, sessions.as_ref().ok()?, device)
        });
        projects.push(ProjectUsage {
            project_id: project.id,
            environment_id: project.environment_id,
            name: project.name,
            home: totals.all,
            breakdown: CATEGORIES.into_iter().zip(totals.parts).collect(),
            writable_layer: Amount::observed(upper),
        });
    }
    let package_cache = match state_device {
        Some(device) => walk.root(&state.join("agent-packages"), device)?.all,
        None => Amount::unknown(),
    };
    walk.check()?;
    Ok(Inventory {
        runtime: if tauri::is_dev() {
            "Tugboat Dev"
        } else {
            "Tugboat"
        },
        scanned_at: chrono::Utc::now().to_rfc3339(),
        host_free: Amount::observed(volume.as_ref().map(|entry| entry.0)),
        volume: volume.map(|entry| entry.2),
        store: availability,
        store_note,
        store_allocation: backing,
        store_internal: Amount::observed(internal),
        homes,
        package_cache,
        guests,
        guest_note,
        projects,
    })
}

#[derive(Default)]
pub(crate) struct Scan(Mutex<Option<(SessionId, Arc<AtomicBool>)>>);

impl Scan {
    fn start(&self, request: SessionId) -> Result<Arc<AtomicBool>, String> {
        let mut state = self.0.lock().map_err(|error| error.to_string())?;
        if let Some((_, cancel)) = state.take() {
            cancel.store(true, Ordering::Release);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        *state = Some((request, cancel.clone()));
        Ok(cancel)
    }

    fn cancel(&self, request: &SessionId) -> Result<(), String> {
        let mut state = self.0.lock().map_err(|error| error.to_string())?;
        if state
            .as_ref()
            .is_some_and(|(current, _)| request == current)
        {
            if let Some((_, cancel)) = state.take() {
                cancel.store(true, Ordering::Release);
            }
        }
        Ok(())
    }
}

#[tauri::command]
pub(crate) async fn storage_scan(
    app: AppHandle,
    state: State<'_, Scan>,
    request: SessionId,
) -> Result<Inventory, String> {
    let cancel = state.start(request)?;
    tauri::async_runtime::spawn_blocking(move || inventory(&Runtime::resolve(&app)?, &cancel))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) fn cancel_storage_scan(
    state: State<'_, Scan>,
    request: SessionId,
) -> Result<(), String> {
    state.cancel(&request)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::File, os::unix::fs::symlink, path::PathBuf};

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
                "storage-scan-{}",
                SessionId::generate().unwrap().argument()
            ));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn measures_allocated_blocks_and_counts_shared_files_once() {
        let fixture = Fixture::new();
        let root = &fixture.0;
        let home = root.join("home");
        let codex = home.join(".tugboat-codex-first");
        let claude = home.join(".tugboat-claude-first");
        fs::create_dir_all(&codex).unwrap();
        fs::create_dir_all(&claude).unwrap();
        let sparse = codex.join("sparse");
        File::create(&sparse)
            .unwrap()
            .set_len(128 * 1024 * 1024)
            .unwrap();
        fs::write(codex.join("payload"), [7; 8192]).unwrap();
        fs::hard_link(codex.join("payload"), claude.join("shared")).unwrap();
        symlink(&home, home.join("cycle")).unwrap();
        symlink(root, home.join("external")).unwrap();
        let device = root.metadata().unwrap().dev();
        let cancel = AtomicBool::new(false);
        let mut walk = Walk::new(&cancel);
        let measured = walk.root(&home, device).unwrap();
        let expected: u64 = [&home, &codex, &claude, &sparse, &codex.join("payload")]
            .iter()
            .map(|path| allocation(&path.metadata().unwrap()).unwrap())
            .sum();
        assert_eq!(measured.all, Amount::measured(expected));
        assert!(expected < 128 * 1024 * 1024);
        assert_eq!(walk.root(&home, device).unwrap().all, Amount::measured(0));
        assert_eq!(
            walk.root(&root.join("missing"), device).unwrap().all,
            Amount::measured(0)
        );
        assert_eq!(
            walk.root(&home.join("external"), device).unwrap().all,
            Amount::unknown()
        );
        assert_eq!(walk.root(&home, device + 1).unwrap().all, Amount::unknown());
        let mut short = Walk::new(&cancel);
        short.remaining = 2;
        assert_eq!(
            short.root(&home, device).unwrap().all.status,
            Coverage::Partial
        );
    }

    #[test]
    fn replacement_scan_cancels_the_previous_request_only() {
        let state = Scan::default();
        let first = SessionId::generate().unwrap();
        let second = SessionId::generate().unwrap();
        let first_cancel = state.start(first.clone()).unwrap();
        let second_cancel = state.start(second.clone()).unwrap();
        state.cancel(&first).unwrap();
        assert!(Walk::new(&first_cancel).check().is_err());
        assert!(Walk::new(&second_cancel).check().is_ok());
        state.cancel(&second).unwrap();
        assert!(Walk::new(&second_cancel).check().is_err());
    }

    #[test]
    fn registry_projects_share_one_home_per_environment_and_missing_store_is_read_only() {
        let fixture = Fixture::new();
        let records = fixture.0.join("records");
        let home = fixture.0.join("runtime");
        fs::create_dir(&records).unwrap();
        let mut registry = crate::projects::Registry::default();
        let runtime = Runtime {
            records: super::super::RecordsDirectory::fixture(&records),
            brig: super::super::Brig {
                executable: fixture.0.join("unavailable"),
                environment: [("HOME".into(), home.display().to_string())].into(),
            },
        };
        let mut home_bytes = 0;
        for name in ["first", "second"] {
            let folder = fixture.0.join(name);
            fs::create_dir(&folder).unwrap();
            let project = registry.register(&folder).unwrap();
            let views = registry.agent_views(&project.id).unwrap();
            assert_eq!(views[0].image_ref, views[1].image_ref);
            let shared = runtime.project_home(&views[0]).unwrap();
            assert_eq!(shared, runtime.project_home(&views[1]).unwrap());
            fs::create_dir_all(&shared).unwrap();
            fs::write(shared.join("fixture"), [7; 8192]).unwrap();
            home_bytes += allocation(&shared.metadata().unwrap()).unwrap()
                + allocation(&shared.join("fixture").metadata().unwrap()).unwrap();
        }
        crate::storage::write(&records.join("projects.json"), &registry).unwrap();
        let scan = inventory(&runtime, &AtomicBool::new(false)).unwrap();
        assert_eq!(scan.projects.len(), 2);
        assert_eq!(scan.homes, Amount::measured(home_bytes));
        assert_eq!(scan.store_allocation, Amount::measured(0));
        assert_eq!(scan.store_internal, Amount::unknown());
        assert!(!home.join(".hull").exists());
        for project in scan.projects {
            assert_eq!(project.writable_layer, Amount::unknown());
        }
        let store = hull::Store::resolve(&runtime).unwrap();
        fs::create_dir_all(store.image.parent().unwrap()).unwrap();
        let sparse = File::create(&store.image).unwrap();
        sparse.set_len(128 * 1024 * 1024).unwrap();
        let scan = inventory(&runtime, &AtomicBool::new(false)).unwrap();
        assert!(
            scan.store == hull::Availability::Detached,
            "{:?}",
            scan.store_note
        );
        assert_eq!(
            scan.store_allocation,
            Amount::observed(allocation(&sparse.metadata().unwrap()))
        );
        assert_eq!(scan.store_internal, Amount::unknown());
        assert!(!store.mount.exists());
    }
}
