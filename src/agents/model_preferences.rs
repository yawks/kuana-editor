//! Project-local ACP model preferences. Only explicit choices are written;
//! reopening an older conversation must not replace the project's last choice.

use std::{path::Path, sync::Mutex};

use serde_json::{Value, json};

use super::session::{ConfigOption, config_option};
use crate::{acp::{Agent, schema}, settings::AgentModel};

static WRITING: Mutex<()> = Mutex::new(());

pub fn read(project: &Path) -> Result<Option<AgentModel>, String> {
    let path = project.join(crate::project_settings::FILE);
    let text = match crate::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Couldn't read {}: {e}", path.display())),
    };
    let value: Value = serde_json::from_str(&crate::settings::strip_jsonc(if text.trim().is_empty() { "{}" } else { &text }))
        .map_err(|e| format!("{} has an error: {e}", path.display()))?;
    if !value.is_object() || value.get("agent_models").is_some_and(|v| !v.is_object()) {
        return Err(format!("{} should contain an object, with an object for agent_models", path.display()));
    }
    let Some(value) = value.pointer("/agent_models/opencode") else { return Ok(None) };
    let preference: AgentModel = serde_json::from_value(value.clone())
        .map_err(|e| format!("agent_models.opencode has an error: {e}"))?;
    if preference.model.trim().is_empty() {
        return Err("agent_models.opencode.model must not be empty".into());
    }
    Ok(Some(preference))
}

/// Edit the nested keys, not a reserialized document: comments, other agents,
/// unrelated settings and unknown keys all survive.
pub fn save(project: &Path, preference: &AgentModel) -> Result<(), String> {
    let _writing = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let path = project.join(crate::project_settings::FILE);
    let text = match crate::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "{\n}\n".into(),
        Err(e) => return Err(format!("Couldn't read {}: {e}", path.display())),
    };
    let text = if text.trim().is_empty() { "{\n}\n".into() } else { text };
    let value: Value = serde_json::from_str(&crate::settings::strip_jsonc(&text))
        .map_err(|e| format!("{} has an error: {e}", path.display()))?;
    if !value.is_object() {
        return Err(format!("{} should contain an object", path.display()));
    }
    for key in ["agent_models", "agent_models.opencode"] {
        let pointer = format!("/{}", key.replace('.', "/"));
        if value.pointer(&pointer).is_some_and(|v| !v.is_object()) {
            return Err(format!("{key} should contain an object"));
        }
    }
    let updated = crate::settings::set_key_path(&text, &["agent_models", "opencode", "model"], Some(&json!(preference.model)));
    let updated = crate::settings::set_key_path(&updated, &["agent_models", "opencode", "effort"], preference.effort.as_ref().map(|s| json!(s)).as_ref());
    if updated != text {
        if crate::fs::is_remote(&path) {
            crate::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
            crate::fs::write(&path, updated.as_bytes()).map_err(|e| e.to_string())?;
        } else {
            crate::state::write_atomic(&path, updated.as_bytes()).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

pub fn options(options: &[schema::SessionConfigOption]) -> Vec<ConfigOption> {
    options.iter().filter_map(|o| config_option(serde_json::to_value(o).ok()?)).collect()
}

pub fn selected(options: &[ConfigOption]) -> Option<AgentModel> {
    let model = options.iter().find(|o| o.category.as_deref() == Some("model") || o.id == "model")?.current.as_str()?.to_string();
    let effort = options.iter().find(|o| o.category.as_deref() == Some("thought_level"))
        .and_then(|o| o.current.as_str()).map(str::to_string);
    Some(AgentModel { model, effort })
}

pub fn automatic_model_problem(options: &[ConfigOption]) -> Option<String> {
    let Some(selected) = selected(options) else {
        return Some("OpenCode did not report its model. Choose a model with /models before sending a message.".into());
    };
    // ACP has no pricing metadata. Known free selectors must be confirmed by
    // the user, never accepted as an automatic startup default.
    let (provider, id) = selected.model.split_once('/').unwrap_or_default();
    if ["opencode", "opencode-go"].contains(&provider) && (id.ends_with("-free") || id == "big-pickle") {
        Some(format!("OpenCode selected {} automatically. No message was sent. Choose your model with /models; Kuana will remember it for this project.", selected.model))
    } else {
        None
    }
}

/// Must complete before a new session becomes ready (or sends a queued prompt).
/// No catalog fallback: a missing/refused preference remains a visible error.
pub async fn restore(
    agent: &Agent,
    session: &str,
    initial: &[schema::SessionConfigOption],
    preference: &AgentModel,
    cwd: &Path,
    mcp: &[Value],
    meta: Option<Value>,
) -> Result<Vec<schema::SessionConfigOption>, String> {
    let mut current = initial.to_vec();
    for (category, desired) in [("model", Some(preference.model.as_str())), ("thought_level", preference.effort.as_deref())] {
        let Some(desired) = desired else { continue };
        let parsed = options(&current);
        let option = parsed.iter().find(|o| o.category.as_deref() == Some(category) || o.id == category)
            .ok_or_else(|| format!("OpenCode did not offer {category}; couldn't restore {}. Choose a model with /models.", preference.model))?;
        if option.current.as_str() == Some(desired) { continue; }
        let response = agent.set_config_option(session, &option.id, json!(desired)).await
            .map_err(|e| format!("Couldn't restore {} ({category}={desired}): {}. No fallback was used; choose a model with /models.", preference.model, e.message))?;
        current = response.config_options;
        let reported = |current: &[schema::SessionConfigOption]| options(current).iter().find(|o| o.id == option.id).map(|o| o.current.clone());
        if reported(&current).as_ref().and_then(Value::as_str) != Some(desired) {
            // OpenCode 2.4.2 may answer Kuana with the old options, then publish
            // the new selection. Reload the empty session once to confirm its
            // persisted selection; never retry the switch or send a prompt.
            current = agent.load_session(session, cwd, mcp.to_vec(), meta.clone()).await
                .map_err(|e| format!("Couldn't confirm {}: {}. No message was sent.", preference.model, e.message))?
                .config_options.unwrap_or_default();
        }
        let reported = reported(&current);
        if reported.as_ref().and_then(Value::as_str) != Some(desired) {
            return Err(format!("OpenCode did not apply {category}={desired} (reported {}). No message was sent; choose a model with /models.",
                reported.unwrap_or(Value::Null)));
        }
    }
    // Changing the effort must not have changed the model behind our back.
    if selected(&options(&current)).as_ref().map(|p| p.model.as_str()) != Some(preference.model.as_str()) {
        return Err(format!("OpenCode did not keep {}. Choose a model with /models.", preference.model));
    }
    Ok(current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::{RpcError, testing::FakeAgent};
    use std::{path::PathBuf, sync::{Arc, Mutex}};

    fn project(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("kuana-model-preferences-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn preference() -> AgentModel {
        AgentModel { model: "openai/gpt-6.1-sol-fast".into(), effort: Some("high".into()) }
    }

    fn offered(model: &str, effort: &str) -> Vec<schema::SessionConfigOption> {
        serde_json::from_value(json!([
            { "id": "model", "category": "model", "name": "Model", "type": "select",
              "currentValue": model, "options": [
                { "value": "opencode/seaglass-alpha-free", "name": "Seaglass Alpha Free" },
                { "value": "openai/gpt-6.1-sol-fast", "name": "Sol Fast" }
              ] },
            { "id": "effort", "category": "thought_level", "name": "Effort", "type": "select",
              "currentValue": effort, "options": [
                { "value": "default", "name": "Default" }, { "value": "high", "name": "High" }
              ] }
        ])).unwrap()
    }

    #[test]
    fn model_preferences_are_project_local_and_preserve_jsonc() {
        let first = project("first");
        let second = project("second");
        let path = first.join(crate::project_settings::FILE);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{
  // Keep the team's editor settings.
  "tab_size": 4,
  "agent_models": {
    // Keep other agents.
    "codex-acp": { "model": "other" },
    "opencode": {
      // Keep this model's comment and unknown settings.
      "model": "old",
      "future_key": true,
    },
  },
}"#).unwrap();
        save(&first, &preference()).unwrap();
        assert_eq!(read(&first).unwrap(), Some(preference()));
        assert_eq!(read(&second).unwrap(), None);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("// Keep the team's editor settings."));
        assert!(text.contains("// Keep other agents."));
        assert!(text.contains("// Keep this model's comment"));
        let value: Value = serde_json::from_str(&crate::settings::strip_jsonc(&text)).unwrap();
        assert_eq!(value["tab_size"], 4);
        assert_eq!(value["agent_models"]["codex-acp"]["model"], "other");
        assert_eq!(value["agent_models"]["opencode"]["future_key"], true);
        let (_, problems) = crate::project_settings::parse(&text);
        assert!(problems.is_empty(), "{problems:?}");
        let changed = AgentModel { model: "provider/another".into(), effort: None };
        save(&first, &changed).unwrap();
        assert_eq!(read(&first).unwrap(), Some(changed));
        assert!(read(&first.join("nested")).unwrap().is_none(), "don't inherit another project's choice");
        std::fs::remove_dir_all(first).unwrap();
        std::fs::remove_dir_all(second).unwrap();
    }

    #[test]
    fn model_preferences_do_not_overwrite_malformed_or_wrongly_typed_settings() {
        let root = project("malformed");
        let path = root.join(crate::project_settings::FILE);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        for text in ["{oops", "[]", r#"{"agent_models": false}"#, r#"{"agent_models":{"opencode":"oops"}}"#] {
            std::fs::write(&path, text).unwrap();
            assert!(save(&root, &preference()).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
        std::fs::write(&path, "").unwrap();
        save(&root, &preference()).unwrap();
        assert_eq!(read(&root).unwrap(), Some(preference()));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn model_preferences_restore_model_then_effort_before_any_prompt() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        let fake = FakeAgent::start(move |_, method, params| {
            assert_eq!(method, "session/set_config_option");
            let mut requests = seen.lock().unwrap();
            requests.push(params.clone());
            Ok(json!({ "configOptions": offered("openai/gpt-6.1-sol-fast",
                if requests.len() == 1 { "default" } else { "high" }) }))
        });
        futures::executor::block_on(async {
            let (agent, _events) = fake.connect().await;
            let restored = restore(&agent, "new", &offered("opencode/seaglass-alpha-free", "default"), &preference(), Path::new("/project"), &[], None).await.unwrap();
            assert_eq!(selected(&options(&restored)), Some(preference()));
        });
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0]["configId"], "model");
        assert_eq!(requests[0]["value"], "openai/gpt-6.1-sol-fast");
        assert_eq!(requests[1]["configId"], "effort");
        assert_eq!(requests[1]["value"], "high");
    }

    #[test]
    fn model_preferences_refuse_unavailable_and_ignored_selections_without_fallback() {
        for ignored in [false, true] {
            let fake = FakeAgent::start(move |_, method, _| {
                assert!(["session/set_config_option", "session/load"].contains(&method), "never send a prompt with the wrong model");
                if ignored { Ok(json!({ "configOptions": offered("opencode/seaglass-alpha-free", "default") })) }
                else { Err(RpcError::internal("Model unavailable")) }
            });
            futures::executor::block_on(async {
                let (agent, events) = fake.connect().await;
                let pump = std::thread::spawn(move || {
                    use futures::StreamExt as _;
                    futures::executor::block_on(events.for_each(|_| futures::future::ready(())));
                });
                let result = restore(&agent, "new", &offered("opencode/seaglass-alpha-free", "default"), &preference(), Path::new("/project"), &[], None).await;
                assert!(result.is_err());
                drop(agent);
                drop(pump);
            });
        }
        assert!(automatic_model_problem(&options(&offered("opencode/seaglass-alpha-free", "default"))).is_some());
        assert!(automatic_model_problem(&options(&offered("openai/gpt-6.1-sol-fast", "default"))).is_none());
    }

    #[test]
    fn model_preferences_confirm_stale_switch_responses_by_reloading_the_empty_session() {
        let fake = FakeAgent::start(|_, method, _| match method {
            "session/set_config_option" => Ok(json!({ "configOptions": offered("openai/gpt-6.1-sol-fast", "default") })),
            "session/load" => Ok(json!({ "configOptions": offered("openai/gpt-6.1-sol-fast", "high") })),
            _ => panic!("a restoration must never send a prompt: {method}"),
        });
        futures::executor::block_on(async {
            let (agent, events) = fake.connect().await;
            let pump = std::thread::spawn(move || {
                use futures::StreamExt as _;
                futures::executor::block_on(events.for_each(|_| futures::future::ready(())));
            });
            let restored = restore(&agent, "new", &offered("opencode/seaglass-alpha-free", "default"),
                &preference(), Path::new("/project"), &[], None).await.unwrap();
            assert_eq!(selected(&options(&restored)), Some(preference()));
            drop(agent);
            drop(pump);
        });
    }

    #[test]
    #[ignore = "opt-in smoke against Kuana's installed OpenCode; sets options but never calls a model"]
    fn model_preferences_embedded_opencode_smoke() {
        let program = PathBuf::from(std::env::var_os("KUANA_OPENCODE_SMOKE_PROGRAM").expect("set the embedded OpenCode binary path"));
        let root = project("embedded");
        let result = futures::executor::block_on(async {
            let launch = crate::acp::Launch { program: program.clone(), args: vec!["acp".into()], env: vec![], cwd: root.clone() };
            let (agent, events) = Agent::spawn(&launch).await.unwrap();
            let pump = std::thread::spawn(move || {
                use futures::StreamExt as _;
                futures::executor::block_on(events.for_each(|_| futures::future::ready(())));
            });
            let response = agent.new_session(&root, vec![], None).await.unwrap();
            let session = response.session_id.to_string();
            let result = restore(&agent, &session, response.config_options.as_deref().unwrap_or_default(), &preference(), &root, &[], None).await;
            // Only our diagnostic session is removed; no provider request was made.
            drop(agent);
            let _ = pump.join();
            let _ = std::process::Command::new(&program).args(["session", "delete", &session]).output();
            result
        });
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(selected(&options(&result.unwrap())), Some(preference()));
    }
}
