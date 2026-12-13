use super::{
    database::{Mapping, now},
    hash,
};
use crate::{
    acp::Connection,
    agent::AgentConfig,
    chat::{ChatRequest, ExecutionMode},
    error::ApiError,
    mcp::{Bridge, HostCall, SERVER_NAME},
    tools::ToolCatalog,
};
use axum::http::StatusCode;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

pub(super) struct Runtime {
    pub connection: Connection,
    pub bridge: Option<Bridge>,
    pub has_tools: bool,
    pub host_calls: mpsc::Receiver<HostCall>,
    pub session: String,
    pub barrier: Option<(&'static str, Value)>,
    pub context_window: Option<u64>,
    calls: mpsc::Sender<HostCall>,
    metadata: Value,
    initial_reasoning_effort: Option<String>,
    catalog: String,
}

#[derive(Debug, PartialEq, Eq)]
struct ModelSelection {
    model: String,
    capacity: Option<u64>,
    reasoning_effort: Option<String>,
}

impl ModelSelection {
    fn params(&self, session: &str) -> Value {
        let mut meta = Map::new();
        if let Some(capacity) = self.capacity {
            meta.insert("contextWindow".to_owned(), json!(capacity));
        }
        if let Some(effort) = &self.reasoning_effort {
            meta.insert("reasoningEffort".to_owned(), json!(effort));
        }
        json!({"sessionId":session,"modelId":self.model,"_meta":meta})
    }

    fn verify<'a>(&self, response: &'a Value) -> Result<&'a Value, ApiError> {
        let state = &response["_meta"]["modelState"];
        let selected = state["availableModels"]
            .as_array()
            .and_then(|models| models.iter().find(|row| row["modelId"] == self.model));
        let accepted = selected.map(|row| &row["_meta"]);
        let unapplied = response["_meta"]["unappliedModelPicks"]
            .as_array()
            .is_some_and(|picks| !picks.is_empty());
        if state["currentModelId"] != self.model || unapplied {
            return Err(ApiError::upstream(
                "agent-host did not acknowledge the requested model configuration",
            ));
        }
        if let Some(capacity) = self.capacity
            && accepted
                .and_then(|meta| {
                    meta.get("contextWindow")
                        .or_else(|| meta.get("totalContextTokens"))
                })
                .and_then(Value::as_u64)
                != Some(capacity)
        {
            return Err(ApiError::upstream(
                "agent-host did not acknowledge the maximum context capacity",
            ));
        }
        if let Some(effort) = self.reasoning_effort.as_deref()
            && accepted
                .and_then(|meta| meta.get("reasoningEffort"))
                .and_then(Value::as_str)
                != Some(effort)
        {
            return Err(ApiError::upstream(
                "agent-host did not acknowledge the requested reasoning_effort",
            ));
        }
        Ok(state)
    }
}

fn current_model(metadata: &Value) -> Option<(&str, &Value)> {
    let models = &metadata["models"];
    let current = models["currentModelId"].as_str()?;
    let model = models["availableModels"]
        .as_array()?
        .iter()
        .find(|model| model["modelId"] == current)?;
    Some((current, model))
}

fn current_reasoning_effort(metadata: &Value) -> Option<String> {
    let (_, model) = current_model(metadata)?;
    model["_meta"]["reasoningEffort"]
        .as_str()
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn supported_reasoning_efforts(meta: &Value) -> Vec<&str> {
    if meta["supportsReasoningEffort"] == Value::Bool(false) {
        return Vec::new();
    }
    meta["reasoningEfforts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            item.get("value")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
        })
        .collect()
}

fn model_selection(
    metadata: &Value,
    requested_effort: Option<&str>,
    initial_effort: Option<&str>,
) -> Result<Option<ModelSelection>, ApiError> {
    let Some((current, model)) = current_model(metadata) else {
        if requested_effort.is_some() {
            return Err(ApiError::upstream(
                "agent-host did not advertise model metadata for reasoning_effort",
            ));
        }
        return Ok(None);
    };
    let meta = &model["_meta"];
    let positive = |value: &Value| {
        value
            .as_u64()
            .filter(|value| *value > 0)
            .ok_or_else(|| ApiError::upstream("agent-host advertised an invalid context capacity"))
    };
    let mut capacity = meta.get("totalContextTokens").map(positive).transpose()?;
    if let Some(windows) = meta.get("contextWindows") {
        let windows = windows
            .as_array()
            .ok_or_else(|| ApiError::upstream("agent-host advertised invalid context windows"))?;
        for value in windows {
            let candidate = positive(value)?;
            capacity = Some(capacity.unwrap_or(0).max(candidate));
        }
    }
    let active_effort = meta["reasoningEffort"].as_str();
    let reasoning_effort = match requested_effort {
        Some(effort) => {
            let supported = supported_reasoning_efforts(meta);
            if !supported.contains(&effort) {
                return Err(ApiError::bad_request(format!(
                    "Model {current} does not support reasoning_effort={effort}"
                )));
            }
            Some(effort.to_owned())
        }
        None => match initial_effort {
            Some(baseline) if active_effort != Some(baseline) => Some(baseline.to_owned()),
            _ => None,
        },
    };
    if capacity.is_none() && reasoning_effort.is_none() {
        return Ok(None);
    }
    Ok(Some(ModelSelection {
        model: current.to_owned(),
        capacity,
        reasoning_effort,
    }))
}

fn control(
    metadata: &Value,
    session: &str,
    mode: ExecutionMode,
) -> Result<Option<(&'static str, Value)>, ApiError> {
    let mode = if mode == ExecutionMode::Plan {
        "plan"
    } else {
        "default"
    };
    if let Some(modes) = metadata["modes"]["availableModes"].as_array() {
        if !modes.iter().any(|option| option["id"] == mode) {
            return Err(ApiError::upstream(format!(
                "agent-host did not advertise requested mode: {mode}"
            )));
        }
        Ok(Some((
            "session/set_mode",
            json!({"sessionId":session,"modeId":mode}),
        )))
    } else {
        Err(ApiError::upstream(
            "agent-host did not advertise session modes",
        ))
    }
}

impl Runtime {
    pub async fn open(
        config: &AgentConfig,
        mapping: &mut Mapping,
        request: &ChatRequest,
        deadline: tokio::time::Instant,
    ) -> Result<(Self, bool), ApiError> {
        let connection = Connection::open(config, &mapping.workspace, Some(&mapping.model)).await?;
        let (calls, host_calls) = mpsc::channel(16);
        let mut runtime = Self {
            connection,
            bridge: None,
            has_tools: false,
            host_calls,
            session: String::new(),
            barrier: None,
            context_window: None,
            calls,
            metadata: Value::Null,
            initial_reasoning_effort: None,
            catalog: String::new(),
        };
        runtime.catalog(request.catalog()?).await?;
        let restored = runtime
            .establish(config, mapping, request, deadline)
            .await?;
        Ok((runtime, restored))
    }

    async fn catalog(&mut self, catalog: ToolCatalog) -> Result<(), ApiError> {
        let key = hash(json!(catalog.tools).to_string());
        let has_tools = !catalog.tools.is_empty();
        if let Some(bridge) = &self.bridge {
            bridge.replace_catalog(catalog)?;
        } else if has_tools {
            if self.connection.capabilities["mcpCapabilities"]["http"] != true {
                return Err(ApiError::upstream("agent-host does not support HTTP MCP"));
            }
            self.bridge = Some(Bridge::open(catalog, self.calls.clone()).await?);
        }
        self.has_tools = has_tools;
        self.catalog = key;
        Ok(())
    }

    fn servers(&self) -> Vec<Value> {
        self.bridge
            .as_ref()
            .map(Bridge::configuration)
            .into_iter()
            .collect()
    }

    async fn configure(&mut self, request: &ChatRequest) -> Result<(), ApiError> {
        self.connection
            .begin_turn(
                &self.session,
                self.bridge.as_ref().map(|_| SERVER_NAME),
                request.execution_mode(),
            )
            .await;
        self.barrier = control(&self.metadata, &self.session, request.execution_mode())?;
        if let Some((method, params)) = &self.barrier {
            self.connection.call(method, params.clone()).await?;
        }
        self.context_window = None;
        if let Some(selection) = model_selection(
            &self.metadata,
            request.reasoning_effort(),
            self.initial_reasoning_effort.as_deref(),
        )? {
            let response = self
                .connection
                .call("session/set_model", selection.params(&self.session))
                .await?;
            let state = selection.verify(&response)?;
            // totalContextTokens is the catalog default; contextWindow is the
            // session selection and takes precedence when present.
            self.metadata["models"] = state.clone();
            self.context_window = selection.capacity;
        }
        // Loading replays history. The mode response is an ordered boundary before the next prompt.
        self.connection.take_pending()?;
        Ok(())
    }

    async fn replace_connection(
        &mut self,
        config: &AgentConfig,
        mapping: &Mapping,
    ) -> Result<(), ApiError> {
        let replacement =
            Connection::open(config, &mapping.workspace, Some(&mapping.model)).await?;
        let old = std::mem::replace(&mut self.connection, replacement);
        old.close().await;
        Ok(())
    }

    async fn establish(
        &mut self,
        config: &AgentConfig,
        mapping: &mut Mapping,
        request: &ChatRequest,
        deadline: tokio::time::Instant,
    ) -> Result<bool, ApiError> {
        if !mapping.grok_id.is_empty() && self.connection.capabilities["loadSession"] == true {
            let budget = deadline.saturating_duration_since(tokio::time::Instant::now()) / 3;
            let result = tokio::time::timeout(budget, async {
                self.metadata = self.connection.load_session(json!({"sessionId":mapping.grok_id,"cwd":mapping.workspace,"mcpServers":self.servers()})).await?;
                self.initial_reasoning_effort = current_reasoning_effort(&self.metadata);
                self.session = mapping.grok_id.clone();
                self.configure(request).await
            }).await.unwrap_or_else(|_| Err(ApiError::upstream("agent-host session restoration timed out")));
            match result {
                Ok(()) => {
                    tracing::info!(grok = %self.session, "load");
                    return Ok(true);
                }
                Err(error) if error.status == StatusCode::BAD_REQUEST => return Err(error),
                Err(error) => {
                    tracing::warn!(grok = %mapping.grok_id, error = ?error.message, "load failed; new")
                }
            }
            self.replace_connection(config, mapping).await?;
        }
        let response = self
            .connection
            .call_ordered(
                "session/new",
                json!({"cwd":mapping.workspace,"mcpServers":self.servers()}),
            )
            .await?;
        self.session = response.value()["sessionId"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 256)
            .ok_or_else(|| ApiError::upstream("agent-host returned an invalid session ID"))?
            .to_owned();
        self.metadata = response.apply();
        self.initial_reasoning_effort = current_reasoning_effort(&self.metadata);
        self.configure(request).await?;
        mapping.grok_id = self.session.clone();
        mapping.created_at = now();
        mapping.ready = false;
        tracing::info!(grok = %self.session, "new");
        Ok(false)
    }

    pub async fn prepare(
        &mut self,
        config: &AgentConfig,
        mapping: &mut Mapping,
        request: &ChatRequest,
        skip: usize,
        deadline: tokio::time::Instant,
    ) -> Result<usize, ApiError> {
        let catalog = request.catalog()?;
        let changed = self.catalog != hash(json!(catalog.tools).to_string());
        if changed {
            self.catalog(catalog).await?;
        }
        if self.connection.take_pending().is_err() {
            self.replace_connection(config, mapping).await?;
            return Ok(
                if self.establish(config, mapping, request, deadline).await? {
                    skip
                } else {
                    0
                },
            );
        }
        if changed {
            let budget = deadline.saturating_duration_since(tokio::time::Instant::now()) / 3;
            let loaded = if self.connection.capabilities["loadSession"] == true {
                tokio::time::timeout(budget, self.connection.load_session(json!({"sessionId":self.session,"cwd":mapping.workspace,"mcpServers":self.servers()}))).await
                    .unwrap_or_else(|_| Err(ApiError::upstream("agent-host tool-session reload timed out")))
            } else {
                Err(ApiError::upstream(
                    "agent-host cannot refresh the existing MCP session",
                ))
            };
            match loaded {
                Ok(metadata) => {
                    if metadata.get("modes").is_some() || metadata.get("models").is_some() {
                        if self.initial_reasoning_effort.is_none() {
                            self.initial_reasoning_effort = current_reasoning_effort(&metadata);
                        }
                        self.metadata = metadata;
                    }
                }
                Err(error) => {
                    tracing::warn!(grok = %self.session, error = ?error.message, "reload failed; new");
                    mapping.ready = false;
                    mapping.grok_id.clear();
                    self.replace_connection(config, mapping).await?;
                    self.establish(config, mapping, request, deadline).await?;
                    return Ok(0);
                }
            }
        }
        if let Err(error) = self.configure(request).await {
            if error.status == StatusCode::BAD_REQUEST {
                return Err(error);
            }
            tracing::warn!(grok = %self.session, error = ?error.message, "reconnect");
            self.replace_connection(config, mapping).await?;
            return Ok(
                if self.establish(config, mapping, request, deadline).await? {
                    skip
                } else {
                    0
                },
            );
        }
        Ok(skip)
    }

    pub fn reasoning_effort(&self) -> Option<&str> {
        let (_, model) = current_model(&self.metadata)?;
        model["_meta"]["reasoningEffort"]
            .as_str()
            .filter(|value| !value.is_empty())
    }

    pub async fn close(self) {
        self.connection.close().await;
        if let Some(bridge) = self.bridge {
            bridge.close().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{current_reasoning_effort, model_selection};
    use axum::http::StatusCode;
    use serde_json::json;

    fn neon_metadata(active_effort: &str) -> serde_json::Value {
        json!({
            "models": {
                "currentModelId": "gemini-4-neon",
                "availableModels": [
                    {
                        "modelId": "gemini-4-neon",
                        "_meta": {
                            "totalContextTokens": 300_000,
                            "contextWindows": [300_000, 1_000_000],
                            "supportsReasoningEffort": true,
                            "reasoningEfforts": [
                                {"id": "low", "value": "low", "default": false},
                                {"id": "medium", "value": "medium", "default": false},
                                {"id": "high", "value": "high", "default": true},
                                {"id": "xhigh", "value": "xhigh", "default": false}
                            ],
                            "reasoningEffort": active_effort
                        }
                    }
                ]
            }
        })
    }

    #[test]
    fn model_selection_applies_and_verifies_requested_reasoning_effort() {
        let metadata = neon_metadata("high");
        assert_eq!(current_reasoning_effort(&metadata).as_deref(), Some("high"));

        let selection = model_selection(&metadata, Some("medium"), Some("high"))
            .expect("valid selection")
            .expect("selection present");
        assert_eq!(
            selection.params("sess-1"),
            json!({
                "sessionId": "sess-1",
                "modelId": "gemini-4-neon",
                "_meta": {
                    "contextWindow": 1_000_000,
                    "reasoningEffort": "medium"
                }
            })
        );

        let accepted = json!({
            "_meta": {
                "modelState": {
                    "currentModelId": "gemini-4-neon",
                    "availableModels": [{
                        "modelId": "gemini-4-neon",
                        "_meta": {"contextWindow": 1_000_000, "reasoningEffort": "medium"}
                    }]
                }
            }
        });
        assert!(selection.verify(&accepted).is_ok());

        let stale = json!({
            "_meta": {
                "modelState": {
                    "currentModelId": "gemini-4-neon",
                    "availableModels": [{
                        "modelId": "gemini-4-neon",
                        "_meta": {"contextWindow": 1_000_000, "reasoningEffort": "high"}
                    }]
                }
            }
        });
        assert!(selection.verify(&stale).is_err());
    }

    #[test]
    fn model_selection_restores_initial_effort_when_omitted_after_override() {
        let unchanged = model_selection(&neon_metadata("high"), None, Some("high"))
            .expect("unchanged")
            .expect("context selection");
        assert_eq!(
            unchanged.params("sess-1"),
            json!({
                "sessionId": "sess-1",
                "modelId": "gemini-4-neon",
                "_meta": {"contextWindow": 1_000_000}
            })
        );

        let restored = model_selection(&neon_metadata("medium"), None, Some("high"))
            .expect("restored")
            .expect("context and effort selection");
        assert_eq!(
            restored.params("sess-1"),
            json!({
                "sessionId": "sess-1",
                "modelId": "gemini-4-neon",
                "_meta": {
                    "contextWindow": 1_000_000,
                    "reasoningEffort": "high"
                }
            })
        );
    }

    #[test]
    fn model_selection_rejects_unsupported_reasoning_effort() {
        let err = model_selection(&neon_metadata("high"), Some("max"), Some("high"))
            .expect_err("unsupported effort must fail");
        assert_eq!(err.status, StatusCode::BAD_REQUEST);

        let composer = json!({
            "models": {
                "currentModelId": "composer-2.5",
                "availableModels": [{
                    "modelId": "composer-2.5",
                    "_meta": {"totalContextTokens": 200_000}
                }]
            }
        });
        let err = model_selection(&composer, Some("medium"), None)
            .expect_err("model without reasoning effort must fail");
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
    }
}
