use serde_json::{json, Value};

pub(super) fn source(name: &str, repository: &str) -> Value {
    let mut paths = Vec::new();
    for collection in ["issues", "pulls"] {
        let path = format!("/api/v3/repos/{repository}/{collection}");
        paths.push(path.clone());
        // Brig uses Go path.Match. A star would also admit endpoints such as issues/events.
        paths.extend((1..=20).map(|length| format!("{path}/{}", "[0-9]".repeat(length))));
    }
    json!({"apiVersion": "brig.sh/v1alpha1", "kind": "Policy", "metadata": {"name": name}, "spec": {
        "egress": {"default": "deny", "deny": [{"host": "api.github.com"}]},
        "routes": [{"name": "github-api", "preset": "github-api",
            "credential": {"secretRef": {"name": name}},
            "request": {"allow": {"methods": ["GET"], "paths": paths}}
        }]
    }})
}

pub(super) fn matches(mut expected: Value, document: &Value) -> bool {
    let route = &mut expected["spec"]["routes"][0];
    route["mode"] = json!("host");
    route["upstream"] = json!("https://api.github.com");
    route["inject"] = json!({"headers":{
        "set":[{"name":"Authorization", "value":"Bearer {value}"}],
        "remove":["Authorization"]
    }});
    route["guest"] =
        json!({"env":{"GH_ENTERPRISE_TOKEN":"{session.token}","GH_HOST":"{route.host}"}});
    *document == expected
}

pub(super) fn require_route(data: &Value) -> Result<(), String> {
    let egress = &data["egress"];
    let denied = egress["deny"]
        .as_array()
        .is_some_and(|rules| rules.iter().any(|rule| rule["host"] == "api.github.com"));
    if data["posture"] != "isolated" || egress["default"] != "deny" || !denied {
        return Err(
            "The GitHub API route requires isolated networking and a direct API denial.".into(),
        );
    }
    Ok(())
}
