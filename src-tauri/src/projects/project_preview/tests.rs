use super::*;
use serde_json::{json, Value};
use std::{
    fs,
    net::{Ipv4Addr, TcpListener},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

pub(in crate::projects) mod live;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "tugboat-preview-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let binary = root.join("brig");
        fs::write(
            &binary,
            include_str!("../../../../tests/fixtures/brig/v0.7.5/project-preview.sh"),
        )
        .unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        Self(root.canonicalize().unwrap())
    }

    fn file(&self) -> PathBuf {
        self.0.join("projects.json")
    }

    fn brig(&self) -> Brig {
        Brig {
            executable: self.0.join("brig"),
            environment: [(
                "BRIG_STATE_DIR".into(),
                self.0.to_string_lossy().into_owned(),
            )]
            .into(),
        }
    }

    fn project(&self, registry: &mut Registry, name: &str) -> Project {
        let folder = self.0.join(name);
        fs::create_dir(&folder).unwrap();
        let project = registry.register(&folder).unwrap();
        self.write(&project, "plan-ports", "[]");
        self.write(&project, "ports", "[]");
        fs::write(project.path.join("fixture-ref"), project.reference()).unwrap();
        self.info(&project, &folder);
        project
    }

    fn home(&self, project: &Project) -> PathBuf {
        self.brig().shared_project_home(project).unwrap()
    }

    fn info(&self, project: &Project, mount: &Path) {
        self.write(project, "info", json!({
            "apiVersion": "brig.sh/v1alpha1", "kind": "Info", "data": {
                "profile": project.profile, "session": project.label, "project": { "host": mount }, "workspace": self.home(project)
            }
        }).to_string());
    }

    fn inventory(&self, projects: &[(&Project, &str)], available: bool) {
        let rows: Vec<Value> = projects.iter().map(|(project, state)| json!({
            "ref": project.reference(), "sandbox": format!("brig-{}", project.reference()), "state": state, "workspace": self.home(project)
        })).collect();
        fs::write(
            self.0.join("inventory"),
            json!({
                "apiVersion": "brig.sh/v1alpha1", "kind": "SandboxList", "data": {
                    "runtime": { "kind": "hull", "available": available }, "sandboxes": rows
                }
            })
            .to_string(),
        )
        .unwrap();
    }

    fn write(&self, project: &Project, name: &str, content: impl AsRef<[u8]>) {
        fs::write(
            self.0.join(format!("{}-{name}", project.reference())),
            content,
        )
        .unwrap();
    }

    fn ports(&self, project: &Project, mapping: Mapping, live: bool) {
        self.write(
            project,
            "plan-ports",
            json!([mapping.publication()]).to_string(),
        );
        self.write(project, "ports", json!([{
            "host": mapping.address().to_string(), "guest": mapping.guest_port, "protocol": "tcp", "live": live
        }]).to_string());
    }

    fn action(
        &self,
        selected: &Project,
        action: Action,
        mapping: Option<Mapping>,
    ) -> Result<View, String> {
        let mut registry = Registry::load(&self.file()).unwrap();
        let project = registry
            .environment(&selected.id, &selected.environment_id)
            .unwrap();
        change(
            &mut registry,
            &self.file(),
            &project,
            &settings::Settings::default(),
            &self.brig(),
            action,
            mapping,
        )
    }

    fn approval(&self, project: &Project) -> Option<Approval> {
        Registry::load(&self.file())
            .unwrap()
            .environment(&project.id, &project.environment_id)
            .unwrap()
            .preview
            .and_then(|items| items.0.into_iter().next())
    }

    fn mutations(&self) -> String {
        fs::read_to_string(self.0.join("mutations")).unwrap_or_default()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn mapping(host_port: u16) -> Mapping {
    Mapping {
        host_port,
        guest_port: 38123,
    }
}

#[test]
fn interrupted_publication_and_closure_reconcile_the_selected_record_on_retry() {
    let fixture = Fixture::new();
    let mut registry = Registry::default();
    let first = fixture.project(&mut registry, "first");
    let second = fixture.project(&mut registry, "second");
    fixture.inventory(&[(&first, "stopped"), (&second, "stopped")], true);
    let mut second_preview = Approval::new(&second, mapping(49157));
    second_preview.phase = Phase::Published;
    fixture.ports(&second, second_preview.mapping, false);
    save(
        &mut registry,
        &fixture.file(),
        &second.id,
        &Approvals(vec![second_preview.clone()]),
    )
    .unwrap();
    assert!(fixture
        .action(&first, Action::Publish, Some(second_preview.mapping))
        .unwrap_err()
        .contains("approved for another project"));
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let preview = mapping(listener.local_addr().unwrap().port());
    assert!(fixture
        .action(&first, Action::Publish, Some(preview))
        .unwrap_err()
        .contains("already in use"));
    assert!(fixture.mutations().is_empty());
    drop(listener);

    fixture.write(&first, "interrupt-publish", "");
    assert!(fixture
        .action(&first, Action::Publish, Some(preview))
        .unwrap_err()
        .contains("could not confirm"));
    assert_eq!(fixture.approval(&first).unwrap().phase, Phase::Publishing);
    let view = fixture
        .action(&first, Action::Publish, Some(preview))
        .unwrap();
    assert_eq!(view.previews[0].status, Status::GuestStopped);
    assert_eq!(fixture.approval(&first).unwrap().phase, Phase::Published);
    assert!(fixture
        .action(
            &first,
            Action::Publish,
            Some(Mapping {
                guest_port: 5000,
                ..preview
            })
        )
        .is_err());

    fixture.write(&first, "interrupt-unpublish", "");
    assert!(fixture
        .action(&first, Action::Close, Some(preview))
        .unwrap_err()
        .contains("could not confirm"));
    assert_eq!(fixture.approval(&first).unwrap().phase, Phase::Closing);
    assert_eq!(
        fixture
            .action(&first, Action::Close, Some(preview))
            .unwrap()
            .previews
            .len(),
        0
    );
    assert!(fixture.approval(&first).is_none());
    fixture.inventory(&[(&first, "running"), (&second, "stopped")], true);
    assert_eq!(
        fixture
            .action(&first, Action::Read, None)
            .unwrap()
            .previews
            .len(),
        0
    );
    assert_eq!(fixture.approval(&second), Some(second_preview));
    assert_eq!(
        fixture
            .action(&second, Action::Read, None)
            .unwrap()
            .previews[0]
            .status,
        Status::GuestStopped
    );
    assert_eq!(
        fixture.mutations(),
        format!(
            "publish {} {}\nunpublish {} {}\n",
            first.reference(),
            preview.publication(),
            first.reference(),
            preview.address()
        )
    );
}

#[test]
fn missing_approval_unexpected_ports_or_unavailable_guest_fail_without_mutation() {
    let fixture = Fixture::new();
    let mut registry = Registry::default();
    let project = fixture.project(&mut registry, "project");
    storage::write(&fixture.file(), &registry).unwrap();
    fixture.inventory(&[(&project, "running")], true);
    let preview = mapping(49157);
    fixture.ports(&project, preview, true);
    fixture.write(&project, "plan-ports", "[]");
    for action in [Action::Read, Action::Close, Action::Publish] {
        assert_eq!(
            fixture.action(&project, action, Some(preview)).unwrap_err(),
            state::REVIEW
        );
    }
    fixture.write(&project, "ports", "[]");
    fixture.info(&project, &fixture.0);
    assert!(fixture
        .action(&project, Action::Close, None)
        .unwrap_err()
        .contains("does not match the selected project"));
    fixture.inventory(&[], false);
    assert!(fixture
        .action(&project, Action::Read, None)
        .unwrap_err()
        .contains("Could not verify the project's Brig guest"));
    fixture.inventory(&[], true);
    assert!(fixture
        .action(&project, Action::Publish, Some(preview))
        .unwrap_err()
        .contains("Prepare the project environment"));
    assert!(fixture.approval(&project).is_none());
    assert!(fixture.mutations().is_empty());
}

#[test]
fn final_open_checks_exact_live_mapping_and_guest_response_even_after_a_ready_read() {
    let fixture = Fixture::new();
    let mut registry = Registry::default();
    let mut project = fixture.project(&mut registry, "project");
    let preview = mapping(49157);
    let mut approval = Approval::new(&project, preview);
    approval.phase = Phase::Published;
    project.preview = Some(Approvals(vec![approval]));
    fixture.inventory(&[(&project, "running")], true);
    fixture.ports(&project, preview, true);
    let brig = fixture.brig();
    let settings = settings::Settings::default();
    let open = |ready, launch: fn(Mapping) -> Result<(), String>| {
        open_verified(&brig, &project, &settings, preview, |_| ready, launch)
    };
    let refuse_launch = |_| panic!("unverified preview opened the browser");
    assert!(open(false, refuse_launch)
        .unwrap_err()
        .contains("Start the guest web server"));
    open(true, |value| {
        assert_eq!(value.url(), "http://127.0.0.1:49157/");
        Ok(())
    })
    .unwrap();
    fixture.ports(&project, mapping(49158), true);
    assert_eq!(open(true, refuse_launch).unwrap_err(), state::REVIEW);
    fixture.write(&project, "plan-ports", "[]");
    fixture.write(&project, "ports", "[]");
    assert!(open(true, refuse_launch)
        .unwrap_err()
        .contains("approved port is unavailable"));
    assert!(fixture.mutations().is_empty());
}

#[test]
fn preparation_matches_the_approved_plan_and_rejects_other_mappings() {
    let fixture = Fixture::new();
    let mut project = fixture.project(&mut Registry::default(), "project");
    let preview = mapping(49157);
    let exact = json!([preview.publication()]);
    assert!(validate_plan_ports(&project, &json!([])).is_ok());
    assert!(validate_plan_ports(&project, &exact).is_err());
    let mut approval = Approval::new(&project, preview);
    project.preview = Some(Approvals(vec![approval.clone()]));
    assert!(validate_plan_ports(&project, &exact).is_err());
    approval.phase = Phase::Published;
    project.preview = Some(Approvals(vec![approval]));
    assert!(validate_plan_ports(&project, &exact).is_ok());
    for ports in [
        json!([]),
        json!([preview.publication(), "127.0.0.1:2000:2000"]),
        json!(["0.0.0.0:49157:38123"]),
        json!(["127.0.0.1:49157:38123/udp"]),
        json!(["127.0.0.1:49157:38124"]),
    ] {
        assert!(validate_plan_ports(&project, &ports).is_err());
    }
}

#[test]
fn two_services_survive_registry_reload_and_close_independently() {
    use std::io::{Read, Write};
    let fixture = Fixture::new();
    let mut registry = Registry::default();
    let project = fixture.project(&mut registry, "multi");
    fixture.inventory(&[(&project, "stopped")], true);
    let listeners = [0, 1].map(|_| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap());
    let [first, second] = [0, 1].map(|index| Mapping {
        host_port: listeners[index].local_addr().unwrap().port(),
        guest_port: 38123 + index as u16,
    });
    drop(listeners);
    let mut original = Approval::new(&project, first);
    original.phase = Phase::Published;
    let mut record = serde_json::to_value(&registry).unwrap();
    record["projects"][0]["preview"] = json!(original);
    storage::write(&fixture.file(), &record).unwrap();
    fixture.ports(&project, first, false);
    let view = fixture
        .action(&project, Action::Publish, Some(second))
        .unwrap();
    assert_eq!(view.previews.len(), 2);
    let reloaded = Registry::load(&fixture.file())
        .unwrap()
        .project(&project.id)
        .unwrap();
    let planned = json!([second.publication(), first.publication()]);
    validate_plan_ports(&reloaded, &planned).unwrap();
    assert!(validate_plan_ports(
        &reloaded,
        &json!([first.publication(), first.publication()])
    )
    .is_err());
    assert!(fixture.action(&project, Action::Close, None).is_err());
    fixture.inventory(&[(&project, "running")], true);
    let ports = [first, second].map(|mapping| json!({
        "host":mapping.address().to_string(),"guest":mapping.guest_port,"protocol":"tcp","live":true
    }));
    fixture.write(&project, "ports", json!(ports).to_string());
    let servers = [first, second].map(|mapping| {
        let listener = TcpListener::bind(mapping.address()).unwrap();
        std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let mut probes = 0;
            while std::time::Instant::now() < deadline {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    continue;
                };
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(1)))
                    .unwrap();
                let mut request = [0; 256];
                stream.read(&mut request).unwrap();
                write!(stream, "HTTP/1.0 200 OK\r\n\r\n{}", mapping.guest_port).unwrap();
                probes += 1;
                if probes == if mapping == first { 2 } else { 4 } {
                    return;
                }
            }
            panic!("missing preview request");
        })
    });
    let view = fixture.action(&project, Action::Read, None).unwrap();
    assert!(view.previews.iter().all(|row| row.status == Status::Ready));
    for mapping in [first, second] {
        assert_eq!(live::read_response(mapping), mapping.guest_port.to_string());
    }
    let view = fixture
        .action(&project, Action::Close, Some(first))
        .unwrap();
    assert_eq!(view.previews.len(), 1);
    assert_eq!(view.previews[0].mapping, second);
    assert_eq!(live::read_response(second), second.guest_port.to_string());
    for server in servers {
        server.join().unwrap();
    }
}
