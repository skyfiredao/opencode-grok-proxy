use crate::{acp::Connection, agent::AgentConfig, chat::sse::unix_time, error::ApiError};
use axum::http::StatusCode;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::sync::{RwLock, watch};

const REFRESH_INTERVAL: Duration = Duration::from_secs(3600);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Model {
    pub id: String,
    pub name: String,
    pub reasoning_efforts: Vec<String>,
}

#[derive(Default)]
pub struct ModelCache {
    cached: RwLock<Option<Vec<Model>>>,
    version: crate::opencode::Version,
    workspace: Option<PathBuf>,
}

pub struct RefreshResult {
    pub models: usize,
    pub config_changed: bool,
}

impl ModelCache {
    pub fn new(version: crate::opencode::Version, workspace: PathBuf) -> Self {
        Self {
            version,
            workspace: Some(workspace),
            ..Self::default()
        }
    }

    pub async fn list(&self) -> Vec<Model> {
        self.cached.read().await.clone().unwrap_or_default()
    }

    pub async fn refresh(
        &self,
        binary: &Path,
        config: &Path,
        base_url: &str,
        token: Option<&str>,
    ) -> Result<RefreshResult, ApiError> {
        let mut models = match &self.workspace {
            Some(workspace) => discover_in(binary, workspace).await?,
            None => discover(binary).await?,
        };
        models.sort_by(|left, right| left.id.cmp(&right.id));
        if self.cached.read().await.as_ref() == Some(&models) {
            return Ok(RefreshResult {
                models: models.len(),
                config_changed: false,
            });
        }
        let path = config.to_owned();
        let base_url = base_url.to_owned();
        let token = token.map(str::to_owned);
        let version = self.version;
        let (models, changed) = tokio::task::spawn_blocking(move || {
            crate::config::configure_for(version, &path, Some(&base_url), token.as_deref(), &models)
                .map(|configured| (models, configured.changed))
                .map_err(|error| error.to_string())
        })
        .await
        .map_err(|error| ApiError::upstream(format!("Model publication task failed: {error}")))?
        .map_err(|error| {
            ApiError::upstream(format!("Cannot synchronize OpenCode models: {error}"))
        })?;
        let count = models.len();
        *self.cached.write().await = Some(models);
        Ok(RefreshResult {
            models: count,
            config_changed: changed,
        })
    }

    pub async fn maintain(
        &self,
        binary: &Path,
        config: &Path,
        base_url: &str,
        token: Option<&str>,
        mut shutdown: watch::Receiver<bool>,
    ) {
        if *shutdown.borrow() {
            return;
        }
        let mut timer = tokio::time::interval(REFRESH_INTERVAL);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = timer.tick() => (),
            }
            let started = Instant::now();
            tracing::debug!("models refresh");
            let result = tokio::select! {
                _ = shutdown.changed() => break,
                result = self.refresh(binary, config, base_url, token) => result,
            };
            match result {
                Ok(result) => {
                    if result.config_changed {
                        tracing::info!(result = "pass", count = result.models, ms = %started.elapsed().as_millis(), config = "updated", "models");
                    } else {
                        tracing::info!(result = "pass", count = result.models, ms = %started.elapsed().as_millis(), "models");
                    }
                }
                Err(error) => {
                    let result = match error.code {
                        "grok_auth_required" => "auth",
                        "grok_model_catalog_error" => "catalog",
                        _ => "error",
                    };
                    tracing::warn!(result, error = ?error.message, ms = %started.elapsed().as_millis(), "models")
                }
            }
        }
    }
}

fn parse_reasoning_efforts(model: &Value) -> Vec<String> {
    let mut efforts = Vec::new();
    let Some(options) = model
        .get("configOptions")
        .and_then(Value::as_array)
        .and_then(|items| items.iter().find(|item| item["id"] == "reasoning_effort"))
        .and_then(|item| item["options"].as_array())
    else {
        return efforts;
    };
    for option in options {
        let Some(value) = option.get("value").and_then(Value::as_str) else {
            continue;
        };
        if value.is_empty() || value.chars().any(|c| c.is_whitespace() || c.is_control()) {
            continue;
        }
        if !efforts.iter().any(|existing| existing == value) {
            efforts.push(value.to_owned());
        }
    }
    efforts
}

pub fn parse(output: &Value) -> Vec<Model> {
    output
        .get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|model| {
            let id = model.get("value")?.as_str()?;
            let name = model.get("name")?.as_str()?;
            if id.is_empty() || id.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return None;
            }
            Some(Model {
                id: id.to_owned(),
                name: name.to_owned(),
                reasoning_efforts: parse_reasoning_efforts(model),
            })
        })
        .collect()
}

pub async fn discover(binary: &Path) -> Result<Vec<Model>, ApiError> {
    let workspace = std::env::current_dir().map_err(|error| {
        ApiError::upstream(format!("Cannot locate model discovery workspace: {error}"))
    })?;
    discover_in(binary, &workspace).await
}

pub async fn discover_in(binary: &Path, workspace: &Path) -> Result<Vec<Model>, ApiError> {
    let operation = async {
        let config = AgentConfig {
            binary: binary.to_owned(),
            timeout: Duration::from_secs(20),
            load_skills: false,
            allow_grok_tools: false,
        };
        let connection = Connection::open(&config, workspace, None).await?;
        let response = connection
            .call("cursor/list_available_models", json!({}))
            .await;
        connection.close().await;
        let models = parse(&response?);
        if models.is_empty() {
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "grok_model_catalog_error",
                "Agent host returned an empty or unrecognized model catalog",
            ));
        }
        Ok(models)
    };
    tokio::time::timeout(Duration::from_secs(20), operation)
        .await
        .map_err(|_| ApiError::upstream("Agent host model discovery timed out"))?
}

pub fn openai(models: &[Model]) -> Value {
    json!({"object":"list", "data":models.iter().map(|m| {
        json!({"id":m.id,"object":"model","created":unix_time(),"owned_by":"grok"})
    }).collect::<Vec<_>>()})
}

pub fn provider_config(
    models: &[Model],
    base_url: &str,
    token: Option<&str>,
    provider: &str,
) -> Value {
    provider_config_for(
        crate::opencode::Version::V2,
        models,
        base_url,
        token,
        provider,
    )
}

pub fn provider_config_for(
    version: crate::opencode::Version,
    models: &[Model],
    base_url: &str,
    token: Option<&str>,
    provider: &str,
) -> Value {
    let inventory: serde_json::Map<String, Value> = models
        .iter()
        .map(|m| {
            let mut definition = match version {
                crate::opencode::Version::V1 => json!({"name":m.name,"tool_call":true,"reasoning":true,
                    "interleaved":{"field":"reasoning_content"},"modalities":{"input":["text"],"output":["text"]}}),
                crate::opencode::Version::V2 => json!({"name":m.name,
                    "capabilities":{"tools":true,"input":["text"],"output":["text"]}}),
            };
            if !m.reasoning_efforts.is_empty() {
                match version {
                    crate::opencode::Version::V1 => {
                        let variants: serde_json::Map<String, Value> = m
                            .reasoning_efforts
                            .iter()
                            .map(|effort| (effort.clone(), json!({"reasoningEffort": effort})))
                            .collect();
                        definition["variants"] = Value::Object(variants);
                    }
                    crate::opencode::Version::V2 => {
                        definition["capabilities"]["reasoning"] = json!({
                            "supported": true,
                            "effort": m.reasoning_efforts
                        });
                    }
                }
            }
            (m.id.clone(), definition)
        })
        .collect();
    let mut providers = serde_json::Map::new();
    let definition = match version {
        crate::opencode::Version::V1 => {
            json!({"npm":"@ai-sdk/openai-compatible","name":"Grok Proxy",
            "options":{"baseURL":base_url,"apiKey":token.unwrap_or("grok-agent")},"models":inventory})
        }
        crate::opencode::Version::V2 => json!({
        "package":"@opencode/ai/providers/openai-compatible", "name":"Grok Proxy",
        "compatibility":{"reasoningField":"reasoning_content"},
        "settings":{"baseURL":base_url,"apiKey":token.unwrap_or("grok-agent")}, "models":inventory
        }),
    };
    providers.insert(provider.to_owned(), definition);
    json!({"$schema":"https://opencode.ai/config.json", (version.providers()):providers})
}

#[cfg(test)]
mod tests {
    use super::{parse, provider_config_for};
    use crate::opencode::Version;
    use serde_json::json;

    #[test]
    fn parse_extracts_reasoning_effort_options_and_ignores_other_config_options() {
        let catalog = json!({
            "models": [
                {
                    "value": "gemini-4-neon",
                    "name": "Gemini 4 Neon",
                    "configOptions": [
                        {
                            "id": "reasoning_effort",
                            "type": "select",
                            "currentValue": "high",
                            "options": [
                                {"value": "low", "name": "Low"},
                                {"value": "medium", "name": "Medium"},
                                {"value": "high", "name": "High"},
                                {"value": "xhigh", "name": "Extra High"}
                            ]
                        },
                        {
                            "id": "fast",
                            "type": "select",
                            "currentValue": "false",
                            "options": [
                                {"value": "false", "name": "Standard"},
                                {"value": "true", "name": "Fast"}
                            ]
                        }
                    ]
                },
                {
                    "value": "composer-2.5",
                    "name": "Composer 2.5",
                    "configOptions": []
                },
                {
                    "value": "auto-smart",
                    "name": "Auto",
                    "configOptions": [
                        {
                            "id": "optimize_for",
                            "type": "select",
                            "options": [{"value": "balanced", "name": "Balance"}]
                        }
                    ]
                }
            ]
        });

        let models = parse(&catalog);
        let v2 = provider_config_for(
            Version::V2,
            &models,
            "http://127.0.0.1:32124/v1",
            None,
            "grok-proxy",
        );
        assert_eq!(
            v2["providers"]["grok-proxy"]["models"]["gemini-4-neon"]["capabilities"]["reasoning"],
            json!({"supported": true, "effort": ["low", "medium", "high", "xhigh"]})
        );
        assert!(
            v2["providers"]["grok-proxy"]["models"]["composer-2.5"]["capabilities"]
                .get("reasoning")
                .is_none()
        );
        assert!(
            v2["providers"]["grok-proxy"]["models"]["auto-smart"]["capabilities"]
                .get("reasoning")
                .is_none()
        );

        let v1 = provider_config_for(
            Version::V1,
            &models,
            "http://127.0.0.1:32124/v1",
            None,
            "grok-proxy",
        );
        assert_eq!(
            v1["provider"]["grok-proxy"]["models"]["gemini-4-neon"]["variants"],
            json!({
                "low": {"reasoningEffort": "low"},
                "medium": {"reasoningEffort": "medium"},
                "high": {"reasoningEffort": "high"},
                "xhigh": {"reasoningEffort": "xhigh"}
            })
        );
        assert!(
            v1["provider"]["grok-proxy"]["models"]["composer-2.5"]
                .get("variants")
                .is_none()
        );
    }
}
