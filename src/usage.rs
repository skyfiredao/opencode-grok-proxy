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

pub fn resolve_handoff(
    reported: Option<Usage>,
    context: Option<Usage>,
    last_occupancy: Option<Usage>,
) -> Option<Usage> {
    if reported.is_some() {
        return resolve(reported, context);
    }
    if let Some(context) = context {
        if let Some(used) = context.context_used_tokens.filter(|&used| used > 0) {
            return Some(context.with_context_occupancy(used));
        }
        return last_occupancy.or(Some(context));
    }
    last_occupancy
}

#[cfg(test)]
mod tests {
    use super::resolve_handoff;
    use crate::stream::Usage;
    use serde_json::json;

    #[test]
    fn handoff_carries_forward_last_occupancy_when_turn_has_no_live_usage() {
        let finished = Usage::from_prompt_meta(&json!({
            "totalTokens": 183_116,
            "usage": {
                "inputTokens": 900_000,
                "outputTokens": 1_200,
                "modelCalls": 5
            }
        }))
        .expect("finished usage");
        let occupancy = finished.context_occupancy().expect("occupancy");
        assert_eq!(occupancy, 183_116);
        let mut last = Usage::default().with_context_occupancy(occupancy);
        last.context_window = Some(1_000_000);

        let handoff = resolve_handoff(None, None, Some(last)).expect("handoff usage");
        assert_eq!(handoff.context_window, Some(1_000_000));
        assert_eq!(
            handoff.openai(),
            json!({
                "prompt_tokens": 183_116,
                "completion_tokens": 0,
                "total_tokens": 183_116
            })
        );
    }

    #[test]
    fn handoff_prefers_live_context_update_over_previous_turn_occupancy() {
        let mut last = Usage::default().with_context_occupancy(183_116);
        last.context_window = Some(1_000_000);
        let live = Usage::context_update(&json!({
            "sessionUpdate": "usage_update",
            "used": 195_000,
            "size": 1_000_000
        }));

        let handoff = resolve_handoff(None, live, Some(last)).expect("live handoff usage");
        assert_eq!(handoff.context_window, Some(1_000_000));
        assert_eq!(
            handoff.openai(),
            json!({
                "prompt_tokens": 195_000,
                "completion_tokens": 0,
                "total_tokens": 195_000
            })
        );
    }

    #[test]
    fn handoff_omits_usage_when_no_protocol_measurement_exists() {
        assert!(resolve_handoff(None, None, None).is_none());
    }

    #[test]
    fn context_occupancy_extracts_single_call_sum_and_rejects_zero() {
        let single = Usage::from_prompt_meta(&json!({
            "usage": {
                "inputTokens": 15_108,
                "outputTokens": 16,
                "modelCalls": 1
            }
        }))
        .expect("single-call usage");
        assert_eq!(single.context_occupancy(), Some(15_124));
        assert_eq!(Usage::default().context_occupancy(), None);
        let zero = Usage::reported(&json!({"inputTokens": 0, "outputTokens": 0})).unwrap();
        assert_eq!(zero.context_occupancy(), None);
    }
}
