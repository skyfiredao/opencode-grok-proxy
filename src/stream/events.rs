use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    #[serde(alias = "cachedReadTokens")]
    pub cache_read_tokens: Option<u64>,
    #[serde(alias = "cachedWriteTokens", alias = "cacheCreationTokens")]
    pub cache_write_tokens: Option<u64>,
    #[serde(alias = "thoughtTokens")]
    pub reasoning_tokens: Option<u64>,
    pub model_calls: Option<u64>,
    #[serde(default)]
    pub usage_is_incomplete: bool,
    #[serde(skip)]
    pub context_window: Option<u64>,
    #[serde(skip)]
    pub context_snapshot: bool,
    #[serde(skip)]
    pub context_used_tokens: Option<u64>,
}

const MAX_SAFE_TOKENS: u64 = 9_007_199_254_740_991;

impl Usage {
    pub fn is_multi_call(&self) -> bool {
        self.model_calls.is_some_and(|calls| calls > 1)
    }

    pub fn context_occupancy(&self) -> Option<u64> {
        self.context_used_tokens
            .or_else(|| {
                self.input_tokens
                    .map(|input| input.saturating_add(self.output_tokens.unwrap_or(0)))
            })
            .filter(|&used| used > 0)
    }

    pub fn with_context_occupancy(self, used: u64) -> Self {
        Self {
            input_tokens: Some(used),
            output_tokens: Some(0),
            usage_is_incomplete: self.usage_is_incomplete,
            context_window: self.context_window,
            context_used_tokens: Some(used),
            ..Self::default()
        }
    }
    pub fn accumulate_reported(&mut self, other: &Self) {
        let sum = |left: Option<u64>, right: Option<u64>| {
            left.zip(right)
                .map(|(left, right)| left.saturating_add(right))
        };
        self.input_tokens = sum(self.input_tokens, other.input_tokens);
        self.output_tokens = sum(self.output_tokens, other.output_tokens);
        self.reasoning_tokens = sum(self.reasoning_tokens, other.reasoning_tokens);
        self.cache_read_tokens = sum(self.cache_read_tokens, other.cache_read_tokens);
        self.cache_write_tokens = sum(self.cache_write_tokens, other.cache_write_tokens);
        self.usage_is_incomplete |= other.usage_is_incomplete;
    }

    pub fn from_context(used: u64, size: u64) -> Option<Self> {
        (size > 0 && used <= MAX_SAFE_TOKENS && size <= MAX_SAFE_TOKENS).then_some(Self {
            context_window: Some(size),
            context_snapshot: true,
            context_used_tokens: Some(used),
            ..Self::default()
        })
    }

    pub fn context_update(update: &Value) -> Option<Self> {
        if update["sessionUpdate"] != "usage_update" {
            return None;
        }
        Self::from_context(update["used"].as_u64()?, update["size"].as_u64()?)
    }

    pub fn reported(value: &Value) -> Option<Self> {
        let usage: Self = serde_json::from_value(value.clone()).ok()?;
        (usage.input_tokens.is_some()
            || usage.output_tokens.is_some()
            || usage.cache_read_tokens.is_some()
            || usage.cache_write_tokens.is_some()
            || usage.reasoning_tokens.is_some()
            || usage.usage_is_incomplete)
            .then_some(usage)
    }

    pub fn from_prompt_meta(meta: &Value) -> Option<Self> {
        let context_total = meta["totalTokens"]
            .as_u64()
            .filter(|&value| value <= MAX_SAFE_TOKENS);
        if let Some(usage) = Self::reported(&meta["usage"]) {
            let reported_total = usage
                .input_tokens
                .unwrap_or(0)
                .saturating_add(usage.output_tokens.unwrap_or(0));
            let reported_cache = usage
                .cache_read_tokens
                .unwrap_or(0)
                .saturating_add(usage.cache_write_tokens.unwrap_or(0));
            if let Some(total) = context_total
                && (usage.is_multi_call() || reported_total > total || reported_cache > total)
            {
                return Some(usage.with_context_occupancy(total));
            }
            return Some(usage);
        }
        context_total.map(|total| Self::default().with_context_occupancy(total))
    }

    pub fn openai(&self) -> Value {
        let mut usage = json!({});
        if let Some(input) = self.input_tokens {
            usage["prompt_tokens"] = json!(input);
        }
        if let Some(output) = self.output_tokens {
            usage["completion_tokens"] = json!(output);
        }
        if let (Some(input), Some(output)) = (self.input_tokens, self.output_tokens) {
            usage["total_tokens"] = json!(input.saturating_add(output));
        }
        if let Some(read) = self.cache_read_tokens {
            usage["prompt_tokens_details"]["cached_tokens"] = json!(read);
        }
        if let Some(write) = self.cache_write_tokens {
            usage["prompt_tokens_details"]["cache_write_tokens"] = json!(write);
        }
        if let Some(reasoning) = self.reasoning_tokens {
            usage["completion_tokens_details"]["reasoning_tokens"] = json!(reasoning);
        }
        if self.context_snapshot {
            usage["grok_proxy"] = json!({
                "source": "context_snapshot",
                "context_window": self.context_window,
                "context_used_tokens": self.context_used_tokens
            });
        }
        if self.usage_is_incomplete {
            usage["grok_proxy"]["usage_is_incomplete"] = json!(true);
        }
        usage
    }
}

#[cfg(test)]
mod tests {
    use super::Usage;
    use crate::usage;
    use serde_json::json;

    #[test]
    fn multi_call_prompt_meta_reports_context_window_not_cumulative_sum() {
        let meta = json!({
            "totalTokens": 200_000,
            "inputTokens": 4_360_000,
            "outputTokens": 12_000,
            "cachedReadTokens": 3_900_000,
            "reasoningTokens": 8_000,
            "usage": {
                "inputTokens": 4_360_000,
                "outputTokens": 12_000,
                "totalTokens": 4_372_000,
                "cachedReadTokens": 3_900_000,
                "cacheCreationTokens": 0,
                "reasoningTokens": 8_000,
                "modelCalls": 22,
                "numTurns": 22
            }
        });
        let parsed = Usage::from_prompt_meta(&meta).expect("multi-call usage");
        assert_eq!(
            parsed.openai(),
            json!({
                "prompt_tokens": 200_000,
                "completion_tokens": 0,
                "total_tokens": 200_000
            })
        );
    }

    #[test]
    fn single_call_prompt_meta_preserves_full_breakdown() {
        let meta = json!({
            "totalTokens": 15_124,
            "inputTokens": 15_108,
            "outputTokens": 16,
            "cachedReadTokens": 14_976,
            "reasoningTokens": 15,
            "usage": {
                "inputTokens": 15_108,
                "outputTokens": 16,
                "totalTokens": 15_124,
                "cachedReadTokens": 14_976,
                "cacheCreationTokens": 0,
                "reasoningTokens": 15,
                "modelCalls": 1,
                "numTurns": 1
            }
        });
        let parsed = Usage::from_prompt_meta(&meta).expect("single-call usage");
        assert_eq!(
            parsed.openai(),
            json!({
                "prompt_tokens": 15_108,
                "completion_tokens": 16,
                "total_tokens": 15_124,
                "prompt_tokens_details": {
                    "cached_tokens": 14_976,
                    "cache_write_tokens": 0
                },
                "completion_tokens_details": {
                    "reasoning_tokens": 15
                }
            })
        );
    }

    #[test]
    fn multi_call_without_meta_total_uses_context_update_in_resolve() {
        let reported = Usage::from_prompt_meta(&json!({
            "usage": {
                "inputTokens": 58_376,
                "outputTokens": 252,
                "cachedReadTokens": 45_824,
                "reasoningTokens": 130,
                "modelCalls": 4
            }
        }));
        let context = Usage::context_update(&json!({
            "sessionUpdate": "usage_update",
            "used": 15_053,
            "size": 1_000_000
        }));
        let resolved = usage::resolve(reported, context).expect("resolved usage");
        assert_eq!(resolved.context_window, Some(1_000_000));
        assert_eq!(
            resolved.openai(),
            json!({
                "prompt_tokens": 15_053,
                "completion_tokens": 0,
                "total_tokens": 15_053
            })
        );
    }
}
