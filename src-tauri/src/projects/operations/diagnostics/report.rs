use super::{gateway_logs::GatewayLogs, Project, FAILED};
use serde_json::Value;

fn digest(value: Option<&Value>) -> Result<&str, String> {
    let Some(value) = value else {
        return Ok("unavailable");
    };
    let text = value.as_str().ok_or(FAILED)?;
    let hash = text.strip_prefix("sha256:").ok_or(FAILED)?;
    if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(FAILED.into());
    }
    Ok(text)
}

fn verification(image: &Value) -> Result<&str, String> {
    let outcome = image["verification"]["outcome"].as_str().ok_or(FAILED)?;
    match outcome {
        "verified" | "not-ours" | "no-tooling" | "unresolved" | "mismatch" | "failed"
        | "unchecked" => Ok(outcome),
        _ => Err(FAILED.into()),
    }
}

fn assets(boot: &Value) -> Result<String, String> {
    let Some(assets) = boot.get("bootAssets") else {
        return Ok("unavailable".into());
    };
    let verified = assets["verified"].as_bool().ok_or(FAILED)?;
    Ok(format!(
        "{} (verified: {verified})",
        digest(assets.get("digest"))?
    ))
}

fn policy_line(policy: &Value, project: &Project) -> Result<String, String> {
    let name = policy["name"].as_str().ok_or(FAILED)?;
    let known = project.policy.as_ref().map(|policy| policy.name.as_str()) == Some(name)
        || crate::projects::project_github_access::approved_policies(project)
            .any(|approved| approved == name);
    if !known {
        return Ok("Earlier policy outside the current registration (details omitted)".into());
    }
    Ok(format!("Policy {name} · {}", digest(policy.get("digest"))?))
}

pub(super) fn boot(row: &Value, project: &Project) -> Result<String, String> {
    let Some(boot) = row.get("boot") else {
        return Ok("Brig has no boot record for this guest.".into());
    };
    let timestamp = boot["bootedAt"].as_str().ok_or(FAILED)?;
    let time = chrono::DateTime::parse_from_rfc3339(timestamp).map_err(|_| FAILED)?;
    let image = &boot["image"];
    let mut lines = vec![
        format!("Boot time {}", time.to_rfc3339()),
        format!("Image {}", digest(image.get("digest"))?),
        format!("Image verification {}", verification(image)?),
        format!("Boot assets {}", assets(boot)?),
    ];
    for policy in boot["policies"].as_array().ok_or(FAILED)? {
        lines.push(policy_line(policy, project)?);
    }
    Ok(lines.join("\n"))
}

pub(super) fn gateway(logs: GatewayLogs) -> String {
    match logs {
        GatewayLogs::Available { text } => return text,
        GatewayLogs::Empty => "No gateway entries.",
        GatewayLogs::Offline => "Offline.",
        GatewayLogs::Timeout => "Partial report. The gateway log timed out.",
        GatewayLogs::OutputLimit => "Partial report. Gateway output exceeded the limit.",
        GatewayLogs::Unavailable | GatewayLogs::Failed => {
            "Partial report. Gateway logs are unavailable."
        }
    }
    .into()
}
