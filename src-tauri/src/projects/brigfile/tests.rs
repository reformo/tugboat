use super::*;
use std::{
    fs,
    os::unix::fs::{symlink, PermissionsExt},
};

const DOCUMENT: &str = r#"apiVersion: brig.sh/v1alpha1
defaultTarget: dev
profiles:
  shell:
    from: builtin:codex
policies:
  isolated:
    file: .brig/project.yaml
targets:
  dev:
    profile: shell
    policies: [isolated]
    overrides: {cpus: 3}
  test:
    profile: shell
"#;

#[test]
fn pinned_brig_reviews_two_targets_and_refuses_stale_or_external_files() {
    let root = std::env::temp_dir().join(format!("tugboat-brigfile-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let folder = root.join("project");
    fs::create_dir_all(folder.join(".brig")).unwrap();
    let project = Registry::default().register(&folder).unwrap();
    let file = folder.join("Brigfile");
    let wrapper = root.join("review");
    let fake_hull = root.join("hull");
    fs::write(
        &wrapper,
        r#"#!/bin/sh
echo "$2" >> "$HOME/trace"
if test "$2" = "plan" && test -e "$HOME/change"; then echo >> "$PWD/Brigfile"; fi
exec "$BUNDLED_BRIG" "$@"
"#,
    )
    .unwrap();
    fs::write(
        &fake_hull,
        "#!/bin/sh\nif test \"$1\" = version; then echo 'hull v0.3.3'; exit 0; fi\nexit 1\n",
    )
    .unwrap();
    for executable in [&wrapper, &fake_hull] {
        fs::set_permissions(executable, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let brig = Brig {
        executable: wrapper,
        environment: [
            ("HOME".into(), root.display().to_string()),
            ("DO_NOT_TRACK".into(), "1".into()),
            ("BRIG_RUNTIME_BIN".into(), fake_hull.display().to_string()),
            ("BRIG_NETWORK".into(), "isolated".into()),
            (
                "BUNDLED_BRIG".into(),
                format!(
                    "{}/../.build/brig-runtime/bin/brig",
                    env!("CARGO_MANIFEST_DIR")
                ),
            ),
        ]
        .into(),
    };
    assert!(review(&brig, &project, None).is_err());
    fs::write(&file, "invalid: input").unwrap();
    assert!(review(&brig, &project, None).is_err());
    fs::write(&file, DOCUMENT).unwrap();
    let policy = folder.join(".brig/project.yaml");
    fs::write(&policy, "apiVersion: brig.sh/v1alpha1\nkind: Policy\nmetadata: {name: project}\nspec: {egress: {default: deny}}\n").unwrap();
    let dev = review(&brig, &project, None).unwrap();
    assert_eq!(dev.selected, "dev");
    assert!(dev.text.contains("CPUs · 3"));
    assert!(dev.text.contains("Policy project"));
    assert_eq!(
        review(&brig, &project, Some("test")).unwrap().selected,
        "test"
    );
    assert!(review(&brig, &project, Some("unknown")).is_err());
    fs::write(root.join("change"), "").unwrap();
    assert!(matches!(review(&brig,&project,None),Err(error) if error == CHANGED));
    fs::rename(&policy, root.join("outside")).unwrap();
    symlink(root.join("outside"), &policy).unwrap();
    assert!(matches!(review(&brig,&project,None),Err(error) if error == INVALID));
    let trace = fs::read_to_string(root.join("trace")).unwrap();
    assert!(trace
        .lines()
        .all(|verb| matches!(verb, "target" | "config" | "plan")));
    assert!(!root.join(".brig/projects.json").exists());
    fs::remove_dir_all(root).unwrap();
}
