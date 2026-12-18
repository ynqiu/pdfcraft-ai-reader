//! Claude Code's stream-json initialization reports the choices shown by its model picker.
use std::collections::HashSet;
use std::io::{BufRead, Write};

use serde_json::{Value, json};

use super::{Reply, model_catalog::Model, protocol};

pub(super) fn unavailable() -> String {
    tl!("Could not read the Claude Code model list. Check the installation and try again.").to_owned()
}

/// Only format an unqualified Claude family and major or major/minor version. Dated releases,
/// deployment IDs and context suffixes remain exact, so distinct choices stay distinct.
fn readable_model_id(id: &str) -> String {
    let Some((family, version)) = id.strip_prefix("claude-").and_then(|s| s.split_once('-')) else { return id.to_owned() };
    let digits = |n: &str| !n.is_empty() && n.len() <= 3 && n.bytes().all(|b| b.is_ascii_digit());
    if family.is_empty() || !family.bytes().all(|b| b.is_ascii_lowercase()) {
        return id.to_owned();
    }
    let version = match version.split_once('-') {
        Some((major, minor)) if digits(major) && digits(minor) => format!("{major}.{minor}"),
        None if digits(version) => version.to_owned(),
        _ => return id.to_owned(),
    };
    let mut name = family.to_owned();
    name[..1].make_ascii_uppercase();
    format!("{name} {version}")
}

fn model_from_row(row: &Value) -> Option<Model> {
    let value = row["value"].as_str().filter(|s| !s.is_empty() && protocol::valid_model_id(s))?;
    let display = row["displayName"].as_str().filter(|s| !s.trim().is_empty() && s.len() <= 512 && !s.chars().any(char::is_control)).unwrap_or(value);
    // ModelInfo.value is the argument supported by the CLI. resolvedModel is its concrete
    // target for this installation and account, and is optional on older CLI versions.
    let resolved = row["resolvedModel"].as_str().filter(|s| !s.is_empty() && protocol::valid_model_id(s));
    let is_default = value == "default";
    let name = if is_default {
        match resolved.filter(|s| *s != "default") {
            Some(model) => readable_model_id(model),
            None if display.bytes().any(|b| b.is_ascii_digit()) => display.to_owned(),
            None => return None,
        }
    } else {
        let model = resolved.unwrap_or(value);
        let title = readable_model_id(model);
        if display == model || title.split_once(' ').is_some_and(|(family, _)| display.eq_ignore_ascii_case(family)) {
            title
        } else if (model == value && title == value) || display.contains(&title) {
            display.to_owned()
        } else {
            format!("{display} ({title})")
        }
    };
    Some(Model { id: if is_default { String::new() } else { value.to_owned() }, name, is_default, efforts: vec![], default_effort: None })
}

pub(super) fn query(mut writer: impl Write, mut reader: impl BufRead) -> Reply<Vec<Model>> {
    let request_id = "pdfcraft-model-list";
    let request = json!({"type":"control_request", "request_id":request_id, "request":{"subtype":"initialize"}});
    serde_json::to_writer(&mut writer, &request).map_err(|_| unavailable())?;
    writer.write_all(b"\n").and_then(|()| writer.flush()).map_err(|_| unavailable())?;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).map_err(|_| unavailable())? == 0 || !line.ends_with('\n') {
            return Err(unavailable());
        }
        let event: Value = serde_json::from_str(&line).map_err(|_| unavailable())?;
        let reply = &event["response"];
        if event["type"] != "control_response" || reply["request_id"] != request_id {
            continue;
        }
        if reply["subtype"] != "success" {
            return Err(unavailable());
        }
        let rows = reply["response"]["models"].as_array().ok_or_else(unavailable)?;
        let mut models = Vec::new();
        let mut seen = HashSet::new();
        for model in rows.iter().filter_map(model_from_row) {
            if seen.insert(model.id.clone()) {
                models.push(model);
            }
        }
        return Ok(models);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versioned_names_follow_the_runtime_and_keep_the_cli_selector() {
        let model = |row: Value| {
            let model = model_from_row(&row).unwrap();
            (model.id, model.name, model.is_default)
        };
        let (id, name, _) = model(json!({"value":"opus","displayName":"Opus","resolvedModel":"claude-opus-6-2"}));
        assert_eq!((id.as_str(), name.as_str()), ("opus", "Opus 6.2"));
        let (id, name, is_default) = model(json!({"value":"default","displayName":"Default (recommended)","resolvedModel":"claude-opus-6-2"}));
        assert!(id.is_empty() && is_default);
        assert_eq!(name, "Opus 6.2");
        let (_, named, _) = model(json!({"value":"team","displayName":"Team model","resolvedModel":"deployment/A-v2"}));
        assert_eq!(named, "Team model (deployment/A-v2)");
        let (_, contextual, _) = model(json!({"value":"opus[1m]","displayName":"Opus (1M context)","resolvedModel":"claude-opus-4-6[1m]"}));
        assert_eq!(contextual, "Opus (1M context) (claude-opus-4-6[1m])");
        let (_, specific, _) = model(json!({"value":"opus","displayName":"Opus 6.2 (1M context)","resolvedModel":"claude-opus-6-2"}));
        assert_eq!(specific, "Opus 6.2 (1M context)");
        assert_eq!(model(json!({"value":"opus","displayName":"Opus","resolvedModel":"claude-opus-5"})).1, "Opus 5");
        assert_eq!(model(json!({"value":"opus","displayName":"Opus 4.8"})).1, "Opus 4.8");
        assert_eq!(model(json!({"value":"default","displayName":"Opus 4.8"})), (String::new(), "Opus 4.8".into(), true));
        assert_eq!(model(json!({"value":"opus","displayName":"Opus","resolvedModel":"bad\nmetadata"})).1, "Opus");
    }

    #[test]
    fn lists_the_local_clis_selections_without_sending_a_question() {
        let reply = json!({"type":"control_response","response":{"request_id":"pdfcraft-model-list","subtype":"success",
            "response":{"models":[{"value":"default","displayName":"Runtime choice"},{"value":"sonnet","displayName":"Sonnet"},
                {"value":"org/my-model","displayName":"My model"},{"value":"sonnet"},{"value":"--invalid"}]}}});
        let input = format!("{{\"type\":\"system\"}}\n{reply}\n");
        let mut sent = Vec::new();
        let models = query(&mut sent, input.as_bytes()).unwrap();
        assert_eq!(models.iter().map(|m| (m.name.as_str(), m.id.as_str())).collect::<Vec<_>>(), [("Sonnet", "sonnet"), ("My model", "org/my-model")]);
        let request: Value = serde_json::from_slice(&sent).unwrap();
        assert_eq!(request["request"]["subtype"], "initialize");
        assert!(request.get("message").is_none());
    }
}
