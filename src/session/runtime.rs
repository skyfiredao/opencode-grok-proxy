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
use serde_json::{Value, json};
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
    catalog: String,
}

fn maximum_context(metadata: &Value) -> Result<Option<(String, u64)>, ApiError> {
    let models = &metadata["models"];
    let Some(current) = models["currentModelId"].as_str() else {
        return Ok(None);
    };
    let Some(model) = models["availableModels"]
        .as_array()
        .and_then(|models| models.iter().find(|model| model["modelId"] == current))
    else {
        return Ok(None);
    };
    let meta = &model["_meta"];
    let positive = |value: &Value| {
        value
            .as_u64()
            .filter(|value| *value > 0)
            .ok_or_else(|| ApiError::upstream("agent-host advertised an invalid context capacity"))
    };
    let mut maximum = meta.get("totalContextTokens").map(positive).transpose()?;
    if let Some(windows) = meta.get("contextWindows") {
        let windows = windows
            .as_array()
            .ok_or_else(|| ApiError::upstream("agent-host advertised invalid context windows"))?;
        for value in windows {
            let capacity = positive(value)?;
            maximum = Some(maximum.unwrap_or(0).max(capacity));
        }
    }
    Ok(maximum.map(|capacity| (current.to_owned(), capacity)))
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
        if let Some((model, capacity)) = maximum_context(&self.metadata)? {
            let response = self
                .connection
                .call(
                    "session/set_model",
                    json!({"sessionId":self.session,"modelId":model,"_meta":{"contextWindow":capacity}}),
                )
                .await?;
            let state = &response["_meta"]["modelState"];
            let selected = state["availableModels"]
                .as_array()
                .and_then(|models| models.iter().find(|row| row["modelId"] == model));
            let accepted = selected.map(|row| &row["_meta"]);
            if state["currentModelId"] != model
                || response["_meta"]["unappliedModelPicks"]
                    .as_array()
                    .is_some_and(|picks| !picks.is_empty())
                || accepted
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
            // totalContextTokens is the catalog default; contextWindow is the
            // session selection and takes precedence when present.
            self.metadata["models"] = state.clone();
            self.context_window = Some(capacity);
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
                self.session = mapping.grok_id.clone();
                self.configure(request).await
            }).await.unwrap_or_else(|_| Err(ApiError::upstream("agent-host session restoration timed out")));
            match result {
                Ok(()) => {
                    tracing::info!(grok = %self.session, "load");
                    return Ok(true);
                }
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

    pub async fn close(self) {
        self.connection.close().await;
        if let Some(bridge) = self.bridge {
            bridge.close().await;
        }
    }
}
