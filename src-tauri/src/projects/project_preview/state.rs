use crate::projects::{EnvironmentId, Project};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, SocketAddrV4};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Mapping {
    pub host_port: u16,
    pub guest_port: u16,
}

impl Mapping {
    pub(super) fn validate(self) -> Result<(), String> {
        if self.host_port == 0 || self.guest_port == 0 {
            return Err("Use a host and guest port from 1 to 65535.".into());
        }
        Ok(())
    }

    pub(super) fn address(self) -> SocketAddrV4 {
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, self.host_port)
    }

    pub(super) fn publication(self) -> String {
        format!("{}:{}", self.address(), self.guest_port)
    }

    pub(super) fn url(self) -> String {
        format!("http://{}/", self.address())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Phase {
    Publishing,
    Published,
    Closing,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Approval {
    pub(crate) environment_id: EnvironmentId,
    pub(super) reference: String,
    pub(super) mapping: Mapping,
    pub(super) phase: Phase,
}

impl Approval {
    pub(crate) fn validate(&self, reference: &str) -> Result<(), String> {
        self.mapping.validate()?;
        if self.reference != reference {
            return Err("Close the local preview before changing its Brig session.".into());
        }
        Ok(())
    }

    pub(super) fn new(project: &Project, mapping: Mapping) -> Self {
        Self {
            environment_id: project.environment_id.clone(),
            reference: project.reference(),
            mapping,
            phase: Phase::Publishing,
        }
    }
}

pub(super) const REVIEW: &str =
    "Brig reported a port outside the approved local preview. Review the session before continuing.";

#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(from = "SavedApprovals")]
pub(crate) struct Approvals(pub(super) Vec<Approval>);

#[derive(Deserialize)]
#[serde(untagged)]
enum SavedApprovals {
    Single(Approval),
    Multiple(Vec<Approval>),
}

impl From<SavedApprovals> for Approvals {
    fn from(saved: SavedApprovals) -> Self {
        match saved {
            SavedApprovals::Single(approval) => Self(vec![approval]),
            SavedApprovals::Multiple(approvals) => Self(approvals),
        }
    }
}

impl Approvals {
    pub(super) fn find(&self, port: u16) -> Option<&Approval> {
        self.0.iter().find(|item| item.mapping.host_port == port)
    }

    pub(crate) fn validate(&self, project: &Project) -> Result<(), String> {
        let mut ports = BTreeSet::new();
        for approval in &self.0 {
            approval.validate(&project.reference())?;
            if approval.environment_id != project.environment_id
                || !ports.insert(approval.mapping.host_port)
            {
                return Err(REVIEW.into());
            }
        }
        Ok(())
    }

    pub(super) fn planned(&self, value: &Value) -> Result<BTreeSet<u16>, String> {
        let ports = value
            .as_array()
            .ok_or("The Brig plan is missing its port list.")?;
        let mut planned = BTreeSet::new();
        for port in ports {
            let approval = self
                .0
                .iter()
                .find(|item| *port == item.mapping.publication())
                .ok_or(REVIEW)?;
            if !planned.insert(approval.mapping.host_port) {
                return Err(REVIEW.into());
            }
        }
        Ok(planned)
    }

    pub(super) fn observed(
        &self,
        data: &Value,
        sandbox: &str,
    ) -> Result<BTreeMap<u16, Observed>, String> {
        if data["sandbox"] != sandbox {
            return Err("The Brig port list belongs to a different sandbox.".into());
        }
        let mut observed = BTreeMap::new();
        for port in data["ports"]
            .as_array()
            .ok_or("The Brig port list is missing.")?
        {
            let approval = self
                .0
                .iter()
                .find(|item| {
                    port["host"] == item.mapping.address().to_string()
                        && port["guest"] == item.mapping.guest_port
                        && port["protocol"] == "tcp"
                })
                .ok_or(REVIEW)?;
            let state = match port["live"].as_bool().ok_or(REVIEW)? {
                true => Observed::Live,
                false => Observed::Recorded,
            };
            if observed.insert(approval.mapping.host_port, state).is_some() {
                return Err(REVIEW.into());
            }
        }
        Ok(observed)
    }
}

pub(crate) fn validate_plan_ports(project: &Project, value: &Value) -> Result<(), String> {
    let approvals = project.preview.clone().unwrap_or_default();
    approvals.validate(project)?;
    let ports = approvals.planned(value)?;
    if ports.len() != approvals.0.len()
        || approvals
            .0
            .iter()
            .any(|approval| approval.phase != Phase::Published)
    {
        return Err("Finish the local preview change in Project settings before preparing this environment.".into());
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Observed {
    Recorded,
    Live,
}
