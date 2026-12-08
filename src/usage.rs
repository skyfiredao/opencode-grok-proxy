use crate::stream::Usage;
use std::{path::PathBuf, time::Duration};

pub async fn publish_capacity(
    version: crate::opencode::Version,
    path: PathBuf,
    model: String,
    capacity: u64,
    selected: bool,
) {
    let cancelled = tokio_util::sync::CancellationToken::new();
    let _guard = cancelled.clone().drop_guard();
    let task = tokio::task::spawn_blocking(move || {
        let publish = if selected {
            crate::config::select_context_limit_for
        } else {
            crate::config::publish_context_limit_for
        };
        publish(version, &path, &model, capacity, &cancelled).map_err(|error| error.to_string())
    });
    match tokio::time::timeout(Duration::from_millis(100), task).await {
        Ok(Ok(Ok(_))) => (),
        Ok(Ok(Err(error))) => {
            tracing::debug!(%error, "OpenCode context capacity publication unavailable")
        }
        Ok(Err(error)) => tracing::debug!(%error, "OpenCode context capacity worker failed"),
        Err(_) => tracing::debug!("OpenCode context capacity publication budget expired"),
    }
}

pub fn resolve(reported: Option<Usage>, context: Option<Usage>) -> Option<Usage> {
    if let Some(mut usage) = reported {
        usage.context_window = context
            .as_ref()
            .and_then(|usage| usage.context_window)
            .or(usage.context_window);
        if usage.is_multi_call()
            && usage.context_used_tokens.is_none()
            && let Some(used) = context.as_ref().and_then(|usage| usage.context_used_tokens)
        {
            return Some(usage.with_context_occupancy(used));
        }
        return Some(usage);
    }
    context
}
