use super::INVALID;
use serde_json::Value;

fn text(value: &Value) -> Result<&str, String> {
    let text = value.as_str().ok_or(INVALID)?;
    if text.is_empty() || text.chars().any(char::is_control) {
        return Err(INVALID.into());
    }
    Ok(text)
}

fn limit(value: &Value) -> Result<u64, String> {
    value
        .as_u64()
        .filter(|value| *value > 0)
        .ok_or_else(|| INVALID.into())
}

fn mount(value: &Value) -> Result<String, String> {
    Ok(format!(
        "{} → {} ({})",
        text(&value["host"])?,
        text(&value["guest"])?,
        text(&value["mode"])?
    ))
}

fn routes(broker: &Value) -> Result<Vec<String>, String> {
    if broker.is_null() || broker["routes"] == serde_json::json!([]) {
        return Ok(vec!["Routes · None".into()]);
    }
    let details = broker["detail"].as_array().ok_or(INVALID)?;
    let mut lines = Vec::new();
    for route in details {
        let destination = match route.get("upstream") {
            Some(value) => text(value)?,
            None => text(&route["preset"])?,
        };
        lines.push(format!(
            "Route {} → {} · {}",
            text(&route["name"])?,
            destination,
            text(&route["policy"])?
        ));
    }
    Ok(lines)
}

pub(super) fn summary(plan: &Value) -> Result<String, String> {
    let target = &plan["target"];
    let origins = &target["origins"];
    let mut lines = vec![
        format!("Target · {}", text(&target["name"])?),
        format!(
            "Profile · {} · {}",
            text(&plan["profile"])?,
            text(&target["profile"]["source"])?
        ),
        format!(
            "Image · {} · {}",
            text(&plan["image"]["ref"])?,
            text(&origins["image"])?
        ),
        format!(
            "CPUs · {} · {}",
            limit(&plan["limits"]["cpus"])?,
            text(&origins["cpus"])?
        ),
        format!(
            "Memory · {} MB · {}",
            limit(&plan["limits"]["mem"])?,
            text(&origins["mem"])?
        ),
        format!(
            "Network · {} · {}",
            text(&plan["posture"])?,
            text(&origins["network"])?
        ),
        format!("Project · {}", mount(&plan["project"])?),
        format!("Home · {}", mount(&plan["home"])?),
    ];
    let policies = target["policies"].as_array().ok_or(INVALID)?;
    if policies.is_empty() {
        lines.push("Policies · None".into());
    }
    for policy in policies {
        lines.push(format!(
            "Policy {} · {}",
            text(&policy["name"])?,
            text(&policy["from"])?
        ));
    }
    lines.extend(routes(&plan["broker"])?);
    if let Some(refused) = plan.get("refused") {
        let reason = refused["reason"]
            .as_str()
            .filter(|value| !value.is_empty())
            .ok_or(INVALID)?;
        lines.insert(0, format!("Refused · {reason}\n"));
    }
    Ok(lines.join("\n"))
}
