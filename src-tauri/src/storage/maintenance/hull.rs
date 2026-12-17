use super::{allocation, checked_metadata, open_directory, read_file, Identity, Runtime};
use crate::{platform::command, projects::Project};
use serde::{Deserialize, Serialize};
use std::{
    ffi::CString,
    fs::{self, File, Metadata},
    os::fd::AsRawFd,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::Duration,
};

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Availability {
    Missing,
    Detached,
    Attached,
    Unsupported,
    Unknown,
}

pub(super) struct Store {
    pub(super) mount: PathBuf,
    pub(super) image: PathBuf,
}

pub(super) struct Observation {
    pub(super) availability: Availability,
    pub(super) image: Option<Metadata>,
    pub(super) mount: Option<Metadata>,
}

impl Store {
    pub(super) fn resolve(runtime: &Runtime) -> Result<Self, String> {
        let root = runtime.brig.runtime_home()?.join(".hull");
        Ok(Self {
            mount: root.join("store"),
            image: root.join("hull-store.sparseimage"),
        })
    }

    pub(super) fn observe(
        &self,
        runtime: &Runtime,
        cancel: &AtomicBool,
    ) -> Result<Observation, String> {
        let image = checked_metadata(&self.image).map_err(|error| error.to_string())?;
        let mount = checked_metadata(&self.mount).map_err(|error| error.to_string())?;
        let (availability, image, mount) = match (image, mount) {
            (None, None) => (Availability::Missing, None, None),
            (None, Some(info)) if info.is_dir() => (Availability::Unsupported, None, None),
            (Some(image), mount)
                if image.is_file()
                    && image.nlink() == 1
                    && mount.as_ref().is_none_or(Metadata::is_dir) =>
            {
                let availability = self.attachment(runtime, &image, mount.as_ref(), cancel)?;
                (availability, Some(image), mount)
            }
            _ => return Err("The Hull store path has an unexpected type.".into()),
        };
        Ok(Observation {
            availability,
            image,
            mount,
        })
    }

    pub(super) fn lease(&self, runtime: &Runtime) -> Result<File, String> {
        let parent = self
            .image
            .parent()
            .ok_or("The Hull store directory is invalid.")?;
        let identity = Identity::directory(parent)?;
        if identity.device != Identity::directory(runtime.brig.runtime_home()?)?.device {
            return Err("The Hull store directory is on an unexpected volume.".into());
        }
        let handle =
            open_directory(parent).map_err(|_| "Could not open the Hull store directory.")?;
        let info = handle
            .metadata()
            .map_err(|_| "Could not verify the Hull store directory.")?;
        if Identity::read(&info)? != identity
            || info.uid() != unsafe { libc::geteuid() }
            || info.mode() & 0o022 != 0
        {
            return Err("The Hull store directory does not have verified ownership.".into());
        }
        if unsafe { libc::flock(handle.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err("Another operation is using the Hull store. Wait and retry.".into());
        }
        Ok(handle)
    }

    pub(super) fn require_idle(&self, observation: &Observation) -> Result<(), String> {
        if observation.availability == Availability::Detached {
            return Ok(());
        }
        let device = observation
            .mount
            .as_ref()
            .filter(|_| observation.availability == Availability::Attached)
            .map(MetadataExt::dev)
            .ok_or("Hull instance activity cannot be verified.")?;
        let directory = self.mount.join("instances");
        if !checked_metadata(&directory)
            .map_err(|_| "Could not verify the Hull instance directory.")?
            .is_some_and(|info| info.is_dir() && info.dev() == device)
        {
            return Err("Could not verify the Hull instance directory.".into());
        }
        let entries =
            fs::read_dir(&directory).map_err(|_| "Could not read the Hull instance directory.")?;
        for (index, entry) in entries.enumerate() {
            if index >= 4096 {
                return Err("The Hull instance inventory exceeds the review limit.".into());
            }
            let entry = entry.map_err(|_| "Could not read a Hull instance entry.")?;
            if !checked_metadata(&entry.path())
                .ok()
                .flatten()
                .is_some_and(|info| info.is_dir() && info.dev() == device)
            {
                return Err("The Hull store includes an unverified instance directory.".into());
            }
            let record = read_file(&entry.path().join("state.json"), 1024 * 1024)?;
            let state: Activity = serde_json::from_slice(
                record
                    .as_deref()
                    .ok_or("A Hull instance has unknown activity.")?,
            )
            .map_err(|_| "A Hull instance has an invalid activity record.")?;
            if entry.file_name() != state.id.as_str() || state.status != "stopped" || state.pid != 0
            {
                return Err("A Hull instance is active or its activity is unknown. Stop the guest and retry.".into());
            }
        }
        Ok(())
    }

    fn attachment(
        &self,
        runtime: &Runtime,
        image: &Metadata,
        mount: Option<&Metadata>,
        cancel: &AtomicBool,
    ) -> Result<Availability, String> {
        let output = command::run(
            Path::new("/usr/bin/hdiutil"),
            &["info".into(), "-plist".into()],
            None,
            &runtime.brig.environment,
            Duration::from_secs(8),
            cancel,
        )?;
        if output.exit_code != Some(0)
            || output.cancelled
            || output.timed_out
            || output.output_exceeded
        {
            return Err("Could not verify where the Hull image is attached.".into());
        }
        let disks: DiskImages = plist::from_bytes(output.stdout.as_bytes())
            .map_err(|_| "Could not read the macOS disk image inventory.")?;
        let mut images = disks
            .images
            .iter()
            .filter(|entry| entry.image_path.as_deref() == Some(&self.image));
        let Some(entry) = images.next() else {
            if mount.is_some_and(|info| info.dev() != image.dev()) {
                return Err("An unexpected volume is mounted at the Hull store.".into());
            }
            return Ok(Availability::Detached);
        };
        let mut mount_points = entry
            .system_entities
            .iter()
            .filter_map(|item| item.mount_point.as_deref());
        if images.next().is_some()
            || mount_points.next() != Some(&self.mount)
            || mount_points.next().is_some()
            || mount.is_none_or(|info| info.dev() == image.dev())
        {
            return Err("The Hull image is attached outside its expected store.".into());
        }
        let marker = checked_metadata(&self.mount.join(".case-sensitive-apfs"))
            .map_err(|error| error.to_string())?;
        if !marker.is_some_and(|info| {
            info.is_file() && mount.is_some_and(|root| root.dev() == info.dev())
        }) {
            return Err("The mounted volume does not have a verified Hull store marker.".into());
        }
        Ok(Availability::Attached)
    }

    pub(super) fn upper(
        &self,
        project: &Project,
        home: &Path,
        sessions: &serde_json::Value,
        device: u64,
    ) -> Option<u64> {
        let sandbox = format!("brig-{}-{}", project.profile, project.label);
        let binding = sessions.get(project.reference())?;
        if binding["sandbox"].as_str()? != sandbox
            || binding["runtime"] != "hull"
            || binding["home"].as_str()? != home.to_str()?
            || binding["project"].as_str()? != project.path.to_str()?
        {
            return None;
        }
        let directory = self.mount.join("instances").join(&sandbox);
        let bytes = read_file(&directory.join("state.json"), 1024 * 1024).ok()??;
        let instance: Instance = serde_json::from_slice(&bytes).ok()?;
        let digest = project.image_ref.split_once('@')?.1;
        let disk = directory.join("rootfs-upper.ext4");
        let descriptor = format!("path={},serial=disk1", disk.to_str()?);
        if instance.id != sandbox
            || instance.backend != "hvi"
            || (instance.image_digest != digest
                && !(project.image_ref == crate::projects::DEFAULT_ENVIRONMENT_IMAGE
                    && instance.image_digest == crate::projects::BASE_ARM64_DIGEST))
            || !matches!(instance.status.as_str(), "running" | "stopped")
            || instance.bundle_dir != directory.join("bundle")
            || !instance
                .command_line
                .windows(2)
                .any(|words| words[0] == "--disk" && words[1] == descriptor)
        {
            return None;
        }
        let info = checked_metadata(&disk).ok()??;
        if !info.is_file() || info.dev() != device || info.nlink() != 1 {
            return None;
        }
        allocation(&info)
    }
}

#[derive(Deserialize)]
struct DiskImages {
    images: Vec<DiskImage>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct DiskImage {
    image_path: Option<PathBuf>,
    #[serde(default)]
    system_entities: Vec<DiskEntity>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct DiskEntity {
    mount_point: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Instance {
    id: String,
    image_digest: String,
    status: String,
    backend: String,
    bundle_dir: PathBuf,
    #[serde(rename = "cmdLine")]
    command_line: Vec<String>,
}

#[derive(Deserialize)]
pub(super) struct Activity {
    pub(super) id: String,
    pub(super) status: String,
    pub(super) pid: u64,
}

pub(super) fn volume(path: &Path) -> Option<(u64, u64, String)> {
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stats = std::mem::MaybeUninit::<libc::statfs>::uninit();
    if unsafe { libc::statfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return None;
    }
    let stats = unsafe { stats.assume_init() };
    let block = u64::from(stats.f_bsize);
    let free = stats.f_bavail.checked_mul(block)?;
    let used = stats
        .f_blocks
        .checked_sub(stats.f_bfree)?
        .checked_mul(block)?;
    let name = unsafe { std::ffi::CStr::from_ptr(stats.f_mntonname.as_ptr()) };
    Some((free, used, name.to_string_lossy().into_owned()))
}
