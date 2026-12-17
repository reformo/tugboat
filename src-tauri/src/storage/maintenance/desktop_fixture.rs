use super::*;

#[test]
#[ignore = "invoked by the disposable storage desktop acceptance harness"]
fn seed_desktop_storage() {
    let root = PathBuf::from(std::env::var_os("TUGBOAT_STORAGE_DESKTOP_FIXTURE").unwrap());
    let root_info = checked_metadata(&root).unwrap().unwrap();
    assert_eq!(root.parent(), Some(Path::new("/private/tmp")));
    assert!(root
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("tbs-ui."));
    assert!(
        root_info.is_dir()
            && root_info.uid() == unsafe { libc::geteuid() }
            && root_info.mode() & 0o077 == 0
    );
    let home = root.join("home");
    assert_eq!(std::env::var_os("HOME").as_deref(), Some(home.as_os_str()));
    assert_eq!(Identity::directory(&home).unwrap().device, root_info.dev());
    assert!(tauri::is_dev());
    let runtime_home = home.join(".tugboat-dev");
    let records = home.join("Library/Application Support/Tugboat Dev");
    let state = runtime_home.join(".brig");
    for directory in [&state, &records, &root.join("first"), &root.join("second")] {
        assert!(checked_metadata(directory).unwrap().is_none());
    }
    fs::create_dir_all(&records).unwrap();
    RecordsDirectory::fixture(&records);
    let mut registry = Registry::default();
    let mut projects = Vec::new();
    for name in ["first", "second"] {
        let directory = root.join(name);
        fs::create_dir(&directory).unwrap();
        let project = registry.register(&directory).unwrap();
        projects.push(serde_json::json!({
            "name": project.name,
            "environment": project.environment_id,
            "home": state.join("tugboat-project-homes").join(format!("{}-{}", project.environment_id, project.label)),
        }));
    }
    crate::storage::write(&records.join("projects.json"), &registry).unwrap();
    crate::storage::write(
        &root.join("fixture.json"),
        &serde_json::json!({
            "records": records, "runtimeHome": runtime_home, "projects": projects,
        }),
    )
    .unwrap();
}

#[test]
#[ignore = "run against a fresh root from storage-desktop.py prepare"]
fn exercise_desktop_storage_runtime() {
    let root = PathBuf::from(std::env::var_os("TUGBOAT_STORAGE_DESKTOP_FIXTURE").unwrap());
    let home = root.join("home");
    let root_info = checked_metadata(&root).unwrap().unwrap();
    assert_eq!(root.parent(), Some(Path::new("/private/tmp")));
    assert!(root
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("tbs-ui."));
    assert!(
        root_info.is_dir()
            && root_info.uid() == unsafe { libc::geteuid() }
            && root_info.mode() & 0o077 == 0
    );
    assert_eq!(std::env::var_os("HOME").as_deref(), Some(home.as_os_str()));
    let runtime = Runtime {
        records: RecordsDirectory::fixture_existing(
            &home.join("Library/Application Support/Tugboat Dev"),
            &"a".repeat(32),
        ),
        brig: Brig {
            executable: runtime::tool("brig").unwrap(),
            environment: command::brig_environment(),
        },
    };
    assert_eq!(
        runtime.brig.runtime_home().unwrap(),
        home.join(".tugboat-dev")
    );
    let store = hull::Store::resolve(&runtime).unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let observation = store.observe(&runtime, &cancel).unwrap();
    assert!(observation.availability == hull::Availability::Attached);
    let foreign = store.mount.join("instances/foreign/state.json");
    let original = read_file(&foreign, 1024).unwrap().unwrap();
    let active: serde_json::Value = serde_json::from_slice(&original).unwrap();
    assert_eq!(
        active,
        serde_json::json!({"id":"foreign","status":"running","pid":0})
    );
    assert!(compact::inspect(&runtime).err().unwrap().contains("active"));
    assert!(guests::inspect(&runtime, "foreign", None).is_err());
    fs::write(&foreign, br#"{"id":"foreign","status":"stopped","pid":0}"#).unwrap();
    assert_eq!(runtime.projects().unwrap().len(), 2);
    let target = runtime
        .projects()
        .unwrap()
        .into_iter()
        .find(|project| project.name == "first")
        .unwrap();
    let _operation = crate::environment::StoreMaintenance::begin().unwrap();
    check_guest_removal(&runtime, &store);
    let (review, _) = compact::inspect(&runtime).unwrap();
    let (before, after) = compact::apply(&runtime, &review).unwrap();
    assert!(after.allocated_bytes < before.allocated_bytes);
    println!(
        "reviewed runtime allocation: {} -> {} allocated bytes",
        before.allocated_bytes, after.allocated_bytes
    );
    for agent in [AgentKind::Codex, AgentKind::ClaudeCode] {
        let (reviewed, _, preview) =
            installations::inspect(&runtime, &target.id, &target.environment_id, agent).unwrap();
        assert_eq!(preview.candidates.len(), 1);
        assert_eq!(preview.protected.len(), 2);
        let result = installations::apply(
            &runtime,
            &target.id,
            &target.environment_id,
            agent,
            &reviewed,
        )
        .unwrap();
        assert_eq!(result.removed.len(), 1);
        assert!(result.skipped.is_empty());
        let (_, _, remaining) =
            installations::inspect(&runtime, &target.id, &target.environment_id, agent).unwrap();
        assert!(remaining.candidates.is_empty());
        println!(
            "{}: removed one verified installation and kept two",
            agent.binary()
        );
    }
}

fn check_guest_removal(runtime: &Runtime, store: &hull::Store) {
    let instances = store.mount.join("instances");
    let guest = instances.join("storage-check");
    fs::create_dir(&guest).unwrap();
    fs::write(
        guest.join("state.json"),
        br#"{"id":"storage-check","status":"stopped","pid":0}"#,
    )
    .unwrap();
    let disk = guest.join("rootfs-upper.ext4");
    fs::write(&disk, [7; 8192]).unwrap();
    let (stale, _, _) = guests::inspect(runtime, "storage-check", None).unwrap();
    fs::rename(&disk, guest.join("original")).unwrap();
    fs::write(&disk, [8; 8192]).unwrap();
    assert!(guests::apply(runtime, &stale).is_err());
    assert!(disk.is_file());
    let (reviewed, _, _) = guests::inspect(runtime, "storage-check", None).unwrap();
    assert_eq!(guests::apply(runtime, &reviewed).unwrap(), "storage-check");
    assert!(!guest.exists());
    assert!(instances.join("foreign/state.json").is_file());
}
