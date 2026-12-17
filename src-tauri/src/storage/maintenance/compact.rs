use super::{
    allocation, checked_metadata, hull, read_file, require_guest_terminals_idle, Identity, Runtime,
};
use crate::{
    platform::{command, runtime},
    projects::EnvironmentId,
    storage,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, Metadata},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::{Duration, UNIX_EPOCH},
};

const CHECKPOINT: &str = "storage-compaction.json";

#[derive(Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    image: Identity,
    path: PathBuf,
}

#[derive(Eq, PartialEq)]
pub(super) struct Target {
    directory: Identity,
    image: Checkpoint,
    image_stamp: String,
    mount: Option<Identity>,
    projects: Vec<(String, EnvironmentId)>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Measurement {
    pub(super) allocated_bytes: u64,
    pub(super) internal_bytes: Option<u64>,
    pub(super) host_free_bytes: Option<u64>,
}

pub(super) fn inspect(runtime: &Runtime) -> Result<(Target, Measurement), String> {
    runtime::require_storage_maintenance()?;
    require_guest_terminals_idle(None)?;
    let store = hull::Store::resolve(runtime)?;
    let observation = store.observe(runtime, &AtomicBool::new(false))?;
    match observation.availability {
        hull::Availability::Missing => {
            return Err("There is no Hull backing image to compact.".into())
        }
        hull::Availability::Unsupported => {
            return Err("This Hull store has no supported backing image.".into())
        }
        _ => {}
    }
    let _lease = store.lease(runtime)?;
    let observation = store.observe(runtime, &AtomicBool::new(false))?;
    store.require_idle(&observation)?;
    let image = observation
        .image
        .as_ref()
        .ok_or("The reviewed backing image is missing.")?;
    let directory = Identity::directory(
        store
            .image
            .parent()
            .ok_or("The Hull store path is invalid.")?,
    )?;
    if image.dev() != directory.device
        || image.uid() != unsafe { libc::geteuid() }
        || image.mode() & 0o022 != 0
        || image.nlink() != 1
    {
        return Err("The Hull backing image does not have verified ownership.".into());
    }
    let mount = match observation.availability {
        hull::Availability::Detached => None,
        hull::Availability::Attached => {
            observation.mount.as_ref().map(Identity::read).transpose()?
        }
        _ => return Err("The Hull store is unavailable.".into()),
    };
    let checkpoint = Checkpoint {
        image: Identity::read(image)?,
        path: store.image.clone(),
    };
    verify_recovery(runtime, &checkpoint, mount.is_some())?;
    let mut projects = runtime
        .projects()?
        .into_iter()
        .map(|project| (project.id, project.environment_id))
        .collect::<Vec<_>>();
    projects.sort_by(|left, right| left.0.cmp(&right.0));
    let measurement = measurement(&store, image, mount.is_some())?;
    let target = Target {
        directory,
        image_stamp: stamp(image, &checkpoint.image)?,
        image: checkpoint,
        mount,
        projects,
    };
    Ok((target, measurement))
}

pub(super) fn stamp(image: &Metadata, identity: &Identity) -> Result<String, String> {
    let created = identity
        .created
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "The backing image creation time is unsupported.")?;
    Ok(format!(
        "{}:{}:{}:{}:{}:{}:{}",
        image.dev(),
        image.ino(),
        image.len(),
        image.mtime(),
        image.mtime_nsec(),
        created.as_secs(),
        created.subsec_nanos()
    ))
}

fn measurement(
    store: &hull::Store,
    image: &Metadata,
    attached: bool,
) -> Result<Measurement, String> {
    Ok(Measurement {
        allocated_bytes: allocation(image).ok_or("The image allocation exceeds the byte limit.")?,
        internal_bytes: attached
            .then(|| hull::volume(&store.mount).map(|(_, used, _)| used))
            .flatten(),
        host_free_bytes: store
            .image
            .parent()
            .and_then(hull::volume)
            .map(|(free, _, _)| free),
    })
}

pub(super) fn apply(
    runtime: &Runtime,
    reviewed: &Target,
) -> Result<(Measurement, Measurement), String> {
    let (current, before) = inspect(runtime)?;
    if current != *reviewed {
        return Err(
            "The Hull store or its project registry changed. Review compaction again.".into(),
        );
    }
    let file = runtime.records.path().join(CHECKPOINT);
    runtime.records.verify()?;
    storage::write(&file, &current.image)?;
    let hull =
        crate::platform::hull::executable().ok_or("The bundled Hull executable is unavailable.")?;
    let mut environment = runtime.brig.environment.clone();
    environment.insert(
        "HOME".into(),
        runtime.brig.runtime_home()?.to_string_lossy().into_owned(),
    );
    environment.insert("TUGBOAT_REVIEWED_HULL_IMAGE".into(), current.image_stamp);
    environment.insert(
        "TUGBOAT_REVIEWED_HULL_MOUNT".into(),
        current
            .mount
            .as_ref()
            .map(|identity| format!("{}:{}", identity.device, identity.inode))
            .unwrap_or_else(|| "detached".into()),
    );
    let result = command::run(
        &hull,
        &["store".into(), "compact".into()],
        None,
        &environment,
        timeout(before.allocated_bytes),
        &AtomicBool::new(false),
    );
    match &result {
        Ok(output) if completed(output) && output.exit_code == Some(0) => {}
        Ok(output)
            if completed(output)
                && output
                    .stderr
                    .lines()
                    .any(|line| line.starts_with("error: review refused: ")) =>
        {
            clear_checkpoint(runtime, &file)?;
            return Err(
                "Hull refused this review because the store changed or is busy. Review it again."
                    .into(),
            );
        }
        _ => return Err(compaction_failure(result.as_ref().ok())),
    }
    let store = hull::Store::resolve(runtime)?;
    let after_image = checked_metadata(&store.image)
        .ok()
        .flatten()
        .filter(Metadata::is_file)
        .ok_or("The compacted image could not be verified.")?;
    if Identity::read(&after_image)? != reviewed.image.image {
        return Err(
            "The backing image changed. Its final allocation could not be verified.".into(),
        );
    }
    let after = measurement(&store, &after_image, false)?;
    clear_checkpoint(runtime, &file)?;
    Ok((before, after))
}

fn timeout(allocated: u64) -> Duration {
    const GIB: u64 = 1024 * 1024 * 1024;
    Duration::from_secs((180 + allocated.div_ceil(GIB).saturating_mul(30)).min(7_200))
}

fn completed(output: &command::CommandOutput) -> bool {
    !output.timed_out && !output.cancelled && !output.output_exceeded && output.exit_code.is_some()
}

fn compaction_failure(output: Option<&command::CommandOutput>) -> String {
    let detail = match output {
        Some(output) if output.output_exceeded => "Hull exceeded the output limit.",
        Some(output) if output.timed_out => "Hull exceeded the compaction time limit.",
        Some(output)
            if output
                .stderr
                .to_ascii_lowercase()
                .contains("no space left on device") =>
        {
            "The host volume needs more free space."
        }
        _ => "Hull could not confirm compaction.",
    };
    format!("{detail} Open the store through Tugboat and stop its guests before retrying.")
}

fn verify_recovery(runtime: &Runtime, current: &Checkpoint, attached: bool) -> Result<(), String> {
    let Some(bytes) = read_file(&runtime.records.path().join(CHECKPOINT), 16 * 1024)? else {
        return Ok(());
    };
    let checkpoint: Checkpoint = serde_json::from_slice(&bytes)
        .map_err(|_| "The saved compaction checkpoint cannot be verified.")?;
    if checkpoint != *current {
        return Err("The interrupted compaction belongs to a different backing image. Its checkpoint was preserved.".into());
    }
    if !attached {
        return Err("Open the store through Tugboat and stop its guests before reviewing the interrupted compaction.".into());
    }
    Ok(())
}

fn clear_checkpoint(runtime: &Runtime, file: &Path) -> Result<(), String> {
    runtime.records.verify()?;
    fs::remove_file(file).map_err(|_| "Could not clear the compaction checkpoint.")?;
    fs::File::open(runtime.records.path())
        .and_then(|directory| directory.sync_all())
        .map_err(|_| "Could not save the compaction result.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{platform::brig::Brig, storage::data_location::RecordsDirectory};

    #[test]
    fn compaction_failure_keeps_interrupted_and_failed_commands_explicit() {
        let mut output = command::CommandOutput {
            stdout: String::new(),
            stderr: String::new(),
            exit_code: Some(1),
            cancelled: false,
            timed_out: false,
            output_exceeded: false,
        };
        assert!(completed(&output));
        assert!(compaction_failure(Some(&output)).contains("could not confirm"));
        output.stderr = "No space left on device".into();
        assert!(compaction_failure(Some(&output)).contains("more free space"));
        output.timed_out = true;
        assert!(!completed(&output));
        assert!(compaction_failure(Some(&output)).contains("time limit"));
        output.output_exceeded = true;
        assert!(compaction_failure(Some(&output)).contains("output limit"));
        assert!(timeout(0) < timeout(100 * 1024 * 1024 * 1024));
    }

    #[test]
    fn compaction_command_bounds_a_hung_or_noisy_fixture() {
        let environment = std::collections::BTreeMap::new();
        let cancellation = AtomicBool::new(false);
        let hung = command::run(
            Path::new("/bin/sleep"),
            &["5".into()],
            None,
            &environment,
            Duration::from_millis(75),
            &cancellation,
        )
        .unwrap();
        assert!(hung.timed_out && !completed(&hung));
        let noisy = command::run(
            Path::new("/usr/bin/yes"),
            &["fixture".into()],
            None,
            &environment,
            Duration::from_secs(5),
            &cancellation,
        )
        .unwrap();
        assert!(noisy.output_exceeded && !completed(&noisy));
        cancellation.store(true, std::sync::atomic::Ordering::Release);
        let canceled = command::run(
            Path::new("/usr/bin/false"),
            &[],
            None,
            &environment,
            Duration::from_secs(1),
            &cancellation,
        )
        .unwrap();
        assert!(canceled.cancelled && canceled.exit_code.is_none());
    }

    #[test]
    #[ignore = "read and run scripts/acceptance/storage-baseline.py with a disposable sparse image"]
    fn compacts_the_reviewed_disposable_store() {
        let root = PathBuf::from(std::env::var_os("TUGBOAT_STORAGE_FIXTURE").unwrap());
        let info = checked_metadata(&root).unwrap().unwrap();
        assert_eq!(root.parent(), Some(Path::new("/private/tmp")));
        assert!(root
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("ts."));
        assert!(
            info.is_dir() && info.uid() == unsafe { libc::geteuid() } && info.mode() & 0o077 == 0
        );
        let home = root.join("home");
        assert_eq!(Identity::directory(&home).unwrap().device, info.dev());
        assert_eq!(std::env::var_os("HOME").as_deref(), Some(home.as_os_str()));
        let records = root.join("native-records");
        assert!(checked_metadata(&records).unwrap().is_none());
        fs::create_dir(&records).unwrap();
        let runtime = Runtime {
            records: RecordsDirectory::fixture(&records),
            brig: Brig {
                executable: runtime::tool("brig").unwrap(),
                environment: command::environment(),
            },
        };
        // This test uses an empty registry and the harness's foreign state record.
        let store = hull::Store::resolve(&runtime).unwrap();
        let observation = store.observe(&runtime, &AtomicBool::new(false)).unwrap();
        assert!(observation.availability == hull::Availability::Attached);
        let foreign = store.mount.join("instances/foreign/state.json");
        let stopped = read_file(&foreign, 1024).unwrap().unwrap();
        fs::write(&foreign, br#"{"id":"foreign","status":"starting","pid":0}"#).unwrap();
        let refusal = inspect(&runtime)
            .err()
            .expect("active foreign instance must block");
        assert!(refusal.contains("active"), "{refusal}");
        fs::write(&foreign, stopped).unwrap();
        println!("busy foreign instance refused");
        let _operation = crate::environment::StoreMaintenance::begin().unwrap();
        let (reviewed, _) = inspect(&runtime).unwrap();
        let (before, after) = apply(&runtime, &reviewed).unwrap();
        assert!(after.allocated_bytes < before.allocated_bytes);
        assert!(after.internal_bytes.is_none());
        println!(
            "native compact: {} -> {} allocated bytes",
            before.allocated_bytes, after.allocated_bytes
        );
        let (reviewed, _) = inspect(&runtime).unwrap();
        let (before, after) = apply(&runtime, &reviewed).unwrap();
        assert_eq!(before.allocated_bytes, after.allocated_bytes);
        println!(
            "native no-op compact: {} allocated bytes",
            after.allocated_bytes
        );
        let checkpoint = runtime.records.path().join(CHECKPOINT);
        storage::write(&checkpoint, &reviewed.image).unwrap();
        let refused = inspect(&runtime)
            .err()
            .expect("an interrupted detached store needs reconciliation");
        assert!(refused.contains("interrupted"));
        let hull = crate::platform::hull::executable().unwrap();
        let run = |arguments: &[&str]| {
            let arguments = arguments
                .iter()
                .map(|value| (*value).into())
                .collect::<Vec<_>>();
            let result = command::run(
                &hull,
                &arguments,
                None,
                &runtime.brig.environment,
                Duration::from_secs(60),
                &AtomicBool::new(false),
            )
            .unwrap();
            assert_eq!(result.exit_code, Some(0), "{}", result.stderr);
        };
        run(&["images"]);
        let (mounted_review, _) = inspect(&runtime).unwrap();
        clear_checkpoint(&runtime, &checkpoint).unwrap();
        run(&["store", "detach"]);
        let refusal = apply(&runtime, &mounted_review)
            .err()
            .expect("review cannot survive a changed mount");
        assert!(refusal.contains("changed"));
        println!("interrupted and stale-mount reviews refused");
    }
}
