use super::*;
use serde_json::json;
use std::{
    fs,
    os::unix::fs::MetadataExt,
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(crate::agents::SessionId::generate().unwrap().argument());
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("instances")).unwrap();
        Self(root)
    }

    fn instance(&self, name: &str, status: &str) -> PathBuf {
        let path = self.0.join("instances").join(name);
        fs::create_dir(&path).unwrap();
        fs::write(
            path.join("state.json"),
            json!({"id":name,"pid":0,"status":status}).to_string(),
        )
        .unwrap();
        path
    }

    fn guests(&self, index: Value) -> Vec<Guest> {
        let store = hull::Store {
            mount: self.0.clone(),
            image: self.0.join("unused"),
        };
        list(
            &store,
            Some(self.0.metadata().unwrap().dev()),
            &index,
            &[],
            &AtomicBool::new(false),
        )
        .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn pairs_brig_sessions_once_and_preserves_unknown_and_running_guests() {
    let fixture = Fixture::new();
    let guest = fixture.instance("brig-test-one", "stopped");
    fs::write(guest.join("rootfs-upper.ext4"), []).unwrap();
    fixture.instance("running", "running");
    fixture.instance("standalone", "stopped");
    symlink(&guest, fixture.0.join("instances/alias")).unwrap();
    let index = json!({"other":{"home":fixture.0.join("instances/alias/home")}});
    assert!(index::protect_folders(&guest, &index, Path::new("/records"), &[]).is_err());
    let guests = fixture.guests(json!({
        "test@one":{"sandbox":"brig-test-one","home":"/private/custom","runtime":"hull"},
        "missing":{"sandbox":"brig-missing","runtime":"hull"}
    }));
    assert_eq!(guests.len(), 5);
    let named = |name: &str| guests.iter().find(|guest| guest.sandbox == name).unwrap();
    assert_eq!(
        named("brig-test-one").reference.as_deref(),
        Some("test@one")
    );
    assert_eq!(named("brig-test-one").writable_bytes, Some(0));
    assert!(named("brig-test-one").blocked.is_none());
    assert!(named("standalone").blocked.is_none());
    assert!(named("running").status == Status::Running);
    for guest in ["running", "alias", "brig-missing"] {
        assert!(named(guest).blocked.is_some());
        assert!(named(guest).writable_bytes.is_none());
    }
}

#[test]
fn protects_ambiguous_bindings_ephemeral_homes_and_unverified_activities() {
    let fixture = Fixture::new();
    for name in ["brig-a", "brig-b", "brig-c", "brig-d", "brig-e"] {
        fixture.instance(name, "stopped");
    }
    fs::write(
        fixture.0.join("instances/brig-e/state.json"),
        br#"{"id":"brig-e","pid":123,"status":"stopped"}"#,
    )
    .unwrap();
    let guests = fixture.guests(json!({
        "a":{"sandbox":"brig-a","runtime":"hull","ephemeral":true,"home":"/private/a"},
        "b":{"sandbox":"brig-b","runtime":"hull","home":"/private/b"},
        "other":{"sandbox":"brig-b","runtime":"hull"},
        "c":{"sandbox":"brig-c","runtime":"nerdctl"},
        "e":{"sandbox":"brig-e","runtime":"hull","home":"/private/e"}
    }));
    assert!(guests.iter().all(|guest| guest.blocked.is_some()));
}

#[test]
fn refuses_unsafe_names_unreadable_and_oversized_brig_indexes() {
    let fixture = Fixture::new();
    let file = fixture.0.join("sessions.json");
    assert_eq!(sessions(&fixture.0).unwrap(), json!({}));
    fs::write(&file, "{}").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    for name in ["--all", "..", "x/y", "/outside", "", &"a".repeat(256)] {
        assert!(!valid_name(name));
        fs::write(&file, json!({"test":{"sandbox":name}}).to_string()).unwrap();
        assert!(sessions(&fixture.0).is_err());
    }
    fs::write(&file, b"[").unwrap();
    assert!(sessions(&fixture.0).is_err());
    fs::write(&file, vec![b' '; 1024 * 1024 + 1]).unwrap();
    assert!(sessions(&fixture.0).is_err());
}

#[test]
fn detects_replaced_disks_and_state_changes_while_retaining_sibling() {
    let fixture = Fixture::new();
    let guest = fixture.instance("first", "stopped");
    let sibling = fixture.instance("second", "stopped");
    let disk = guest.join("rootfs-upper.ext4");
    fs::write(&disk, "one").unwrap();
    let device = guest.metadata().unwrap().dev();
    let stamp = |path: &Path| instance::instance_stamp(path, device).unwrap();
    let original = stamp(&guest);
    let second = stamp(&sibling);
    fs::rename(&disk, fixture.0.join("old")).unwrap();
    fs::write(&disk, "one").unwrap();
    let replacement = stamp(&guest);
    assert_ne!(original, replacement);
    fs::write(
        guest.join("state.json"),
        br#"{"id":"first","pid":1,"status":"running"}"#,
    )
    .unwrap();
    assert_ne!(replacement, stamp(&guest));
    assert_eq!(second, stamp(&sibling));
}
