use super::*;
use serde_json::json;
use std::{fs, os::unix::fs::PermissionsExt};

#[test]
fn scopes_recorded_boot_and_exports_only_the_reviewed_snapshot() {
    let root = std::env::temp_dir().join(format!("tugboat-support-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let mut registry = Registry::default();
    fs::create_dir(root.join("a")).unwrap();
    fs::create_dir(root.join("b")).unwrap();
    let mut project = registry.register(&root.join("a")).unwrap();
    let sibling = registry.register(&root.join("b")).unwrap();
    project.policy = Some(projects::Policy {
        name: "current".into(),
        owned: true,
        fingerprint: Some("changed".into()),
    });
    let brig = Brig {
        executable: root.join("brig"),
        environment: [("BRIG_STATE_DIR".into(), root.display().to_string())].into(),
    };
    fs::write(
        &brig.executable,
        r#"#!/bin/sh
case "$2" in
ls|info) exec /bin/cat "$BRIG_STATE_DIR/$2";;
--gateway) echo "synthetic-secret";;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&brig.executable, fs::Permissions::from_mode(0o700)).unwrap();
    let sandbox = format!("brig-{}-{}", project.profile, project.label);
    let home = brig.shared_project_home(&project).unwrap();
    fs::write(root.join("info"), json!({"apiVersion":"brig.sh/v1alpha1","kind":"Info","data":{
        "profile":project.profile,"session":project.label,"workspace":home,"sandbox":sandbox,"project":{"host":project.path}
    }}).to_string()).unwrap();
    let digest = format!("sha256:{}", "a".repeat(64));
    let mut row = json!({"ref":project.reference(), "state":"running","workspace":home,"sandbox":sandbox,"boot":{
        "bootedAt":"2026-12-17T11:23:45Z","image":{"ref":"synthetic-secret","digest":digest,"verification":{"outcome":"verified"}},
        "bootAssets":{"verified":true,"digest":digest},"policies":[{"name":"current","digest":digest},{"name":"synthetic-secret"}]
    }});
    let read = |row: &serde_json::Value| {
        fs::write(root.join("ls"), json!({"apiVersion":"brig.sh/v1alpha1","kind":"SandboxList","data":{
            "runtime":{"kind":"hull","available":true},"sandboxes":[row,{"sandbox":"other","state":"running","ref":sibling.reference(),"boot":"synthetic-secret"}]
        }}).to_string()).unwrap();
        collect(brig.clone(), &project)
    };
    let preview = read(&row).unwrap();
    assert!(preview.text.contains("2026-12-17"));
    assert!(preview.text.contains(&format!("Policy current · {digest}")));
    assert!(!preview.text.contains("synthetic-secret"));
    assert!(!preview.text.contains(&sibling.reference()));
    let file = root.join("saved.txt");
    let review = Review(Mutex::new(Some(preview.clone())));
    assert!(export(&review, &sibling, &preview.fingerprint, &file).is_err());
    assert!(export(&review, &project, "stale", &file).is_err());
    assert!(!file.exists());
    export(&review, &project, &preview.fingerprint, &file).unwrap();
    assert_eq!(fs::read_to_string(file).unwrap(), preview.text);
    row["state"] = json!("stopped");
    row["boot"]["bootedAt"] = json!("synthetic-secret");
    assert!(read(&row).is_err());
    row.as_object_mut().unwrap().remove("boot");
    assert!(read(&row).unwrap().text.contains("no boot record"));
    row["workspace"] = json!("/wrong");
    assert!(read(&row).is_err());
    assert!(report::gateway(gateway_logs::GatewayLogs::Timeout).contains("timed out"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
#[ignore = "requires the two running disposable project preview guests"]
fn exports_the_registered_guest_boot_without_the_sibling() {
    use crate::projects::project_preview::tests::live::{register, Proof, PROOF_POLICY};
    let root = std::path::PathBuf::from(std::env::var_os("TUGBOAT_PREVIEW_PROOF_ROOT").unwrap());
    let proof = Proof::new(&root, root.join("unused.json"));
    let mut registry = Registry::default();
    let mut project = register(&mut registry, &root, "a");
    let sibling = register(&mut registry, &root, "b");
    proof.boot_id(&project);
    proof.boot_id(&sibling);
    project.policy = Some(projects::Policy {
        name: PROOF_POLICY.into(),
        owned: false,
        fingerprint: None,
    });
    let preview = collect(proof.brig, &project).unwrap();
    assert!(preview.text.contains("Image verification verified"));
    assert!(preview.text.contains("Boot assets sha256:"));
    assert!(preview
        .text
        .contains(&format!("Policy {PROOF_POLICY} · sha256:")));
    assert!(preview.text.contains(&project.reference()));
    assert!(!preview.text.contains(&sibling.reference()));
    let file = root.join(format!("support-{}.txt", std::process::id()));
    assert!(!file.exists());
    let review = Review(Mutex::new(Some(preview.clone())));
    export(&review, &project, &preview.fingerprint, &file).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), preview.text);
    fs::remove_file(file).unwrap();
}
