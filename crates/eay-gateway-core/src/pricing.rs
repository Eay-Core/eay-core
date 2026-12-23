//! Estimated request cost from token counts. Subscription accounts don't bill per token,
//! so this is "what it would cost on the API" — useful to compare usage, not an invoice.

/// USD per million tokens: (input, output, cached input). Most specific id first; matched by substring.
/// Covers major cloud & subscription providers so cost comparisons work across models.
const PRICES: &[(&str, f64, f64, f64)] = &[
    // Anthropic Claude
    ("claude-fable-5-2", 8.0, 40.0, 0.2),
    ("claude-fable-5-1", 10.0, 50.0, 0.25),
    ("claude-fable-5", 10.0, 50.0, 1.0),
    ("claude-opus-5-6", 4.0, 20.0, 0.2),
    ("claude-opus-5-5", 4.0, 20.0, 0.2),
    ("claude-opus-5", 5.0, 25.0, 0.5),
    ("claude-opus-4-8", 5.0, 25.0, 0.5),
    ("claude-opus-4-7", 5.0, 25.0, 0.5),
    ("claude-opus-4-6", 5.0, 25.0, 0.5),
    ("claude-opus-4-5", 5.0, 25.0, 0.5),
    ("claude-opus-4", 15.0, 75.0, 1.5),
    ("claude-sonnet-5-6", 2.0, 10.0, 0.1),
    ("claude-sonnet-5-5", 2.0, 10.0, 0.1),
    ("claude-sonnet-5", 2.0, 10.0, 0.2),
    ("claude-sonnet-4", 3.0, 15.0, 0.3),
    ("claude-3-7-sonnet", 3.0, 15.0, 0.3),
    ("claude-3-5-sonnet", 3.0, 15.0, 0.3),
    ("claude-haiku-5-5", 0.1, 0.5, 0.01),
    ("claude-haiku-4", 1.0, 5.0, 0.1),
    ("claude-3-5-haiku", 0.8, 4.0, 0.08),
    // OpenAI GPT / o-series / Codex
    ("gpt-6.3-astra", 8.0, 40.0, 0.4),
    ("gpt-6.2-astra", 8.0, 40.0, 0.4),
    ("gpt-6.2-sol", 2.0, 10.0, 0.1),
    ("gpt-6.1-sol", 2.0, 10.0, 0.1),
    ("gpt-6.1-terra", 1.0, 5.0, 0.05),
    ("gpt-6-astra", 10.0, 50.0, 1.0),
    ("gpt-6-sol", 2.0, 10.0, 0.2),
    ("gpt-6-luna", 0.1, 0.5, 0.01),
    ("gpt-5.6-sol", 5.0, 30.0, 0.5),
    ("gpt-5.6-terra", 2.0, 12.0, 0.2),
    ("gpt-5.6-luna", 0.2, 1.2, 0.02),
    ("gpt-5.5-pro", 30.0, 180.0, 30.0),
    ("gpt-5.5", 5.0, 30.0, 0.5),
    ("gpt-5.4-pro", 30.0, 180.0, 30.0),
    ("gpt-5.4-mini", 0.75, 4.5, 0.075),
    ("gpt-5.4-nano", 0.2, 1.25, 0.02),
    ("gpt-5.4", 2.5, 15.0, 0.25),
    ("gpt-5.3-codex", 1.75, 14.0, 0.175),
    ("gpt-5.2-pro", 21.0, 168.0, 21.0),
    ("gpt-5.2", 1.75, 14.0, 0.175),
    ("gpt-5-nano", 0.05, 0.4, 0.005),
    ("gpt-5-mini", 0.25, 2.0, 0.025),
    ("gpt-5-codex", 1.25, 10.0, 0.125),
    ("gpt-5", 1.25, 10.0, 0.125),
    ("codex-mini", 1.5, 6.0, 0.375),
    ("gpt-4.1-nano", 0.1, 0.4, 0.025),
    ("gpt-4.1-mini", 0.4, 1.6, 0.1),
    ("gpt-4.1", 2.0, 8.0, 0.5),
    ("gpt-4o-mini", 0.15, 0.6, 0.075),
    ("gpt-4o", 2.5, 10.0, 1.25),
    ("o4-mini", 1.1, 4.4, 0.275),
    ("o3-mini", 1.1, 4.4, 0.275),
    ("o3-pro", 20.0, 80.0, 5.0),
    ("o3", 2.0, 8.0, 0.5),
    // Google Gemini
    ("gemini-4-carbon", 4.0, 20.0, 0.2),
    ("gemini-4-argon", 4.0, 20.0, 0.2), // served by Carbon
    ("gemini-4-neon", 3.0, 15.0, 0.15),
    ("gemini-4-hydrogen", 1.5, 7.5, 0.075),
    ("gemini-helium", 1.5, 7.5, 0.075),
    // 3.8 and 3.6 Flash: the price from 2027-01-01; it is half that before.
    ("gemini-3.8-flash", 1.5, 7.5, 0.15),
    ("gemini-3.6-flash", 1.5, 7.5, 0.15),
    ("gemini-3.5-flash-lite", 0.3, 2.5, 0.03),
    ("gemini-3.5-flash", 1.5, 7.5, 0.15), // served by 3.6 Flash
    ("gemini-3.1-pro", 2.0, 12.0, 0.2),
    ("gemini-3.1-flash-lite", 0.25, 1.5, 0.025),
    ("gemini-3-flash-lite", 0.1, 0.4, 0.025),
    ("gemini-3-flash", 0.5, 3.0, 0.05),
    ("gemini-3.8-pro", 1.25, 10.0, 0.31),
    ("gemini-3.5-pro", 1.25, 10.0, 0.31),
    ("gemini-3-pro", 1.25, 10.0, 0.31),
    ("gemini-3", 0.5, 3.0, 0.125),
    ("gemini-2.5-flash-lite", 0.1, 0.4, 0.01),
    ("gemini-2.5-pro", 1.25, 10.0, 0.31),
    ("gemini-2.5-flash", 0.3, 2.5, 0.075),
    ("gemini-2.0-flash-lite", 0.075, 0.3, 0.018),
    ("gemini-2.0-flash", 0.1, 0.4, 0.025),
    ("gemini-1.5-pro", 1.25, 5.0, 0.31),
    ("gemini-1.5-flash", 0.075, 0.3, 0.018),
    // DeepSeek
    ("deepseek-r1", 0.55, 2.19, 0.14),
    ("deepseek-reasoner", 0.55, 2.19, 0.14),
    ("deepseek", 0.28, 0.42, 0.028),
    // MiniMax
    ("minimax-m2", 0.3, 1.2, 0.03),
    ("minimax-m1", 0.4, 2.2, 0.04),
    ("minimax", 0.3, 1.2, 0.03),
    // Zhipu GLM
    ("glm-5", 0.6, 2.4, 0.12),
    ("glm-4.5-air", 0.2, 1.1, 0.04),
    ("glm-4.5", 0.6, 2.2, 0.12),
    ("glm-4", 0.5, 1.5, 0.1),
    // Moonshot / Kimi
    ("kimi-k2", 0.6, 2.5, 0.15),
    ("kimi", 0.5, 2.0, 0.1),
    ("moonshot", 0.5, 2.0, 0.1),
    // Alibaba Qwen
    ("qwen3-coder", 0.3, 1.2, 0.06),
    ("qwen3", 0.25, 1.0, 0.05),
    ("qwen-2.5-coder", 0.2, 0.6, 0.04),
    ("qwen", 0.2, 0.8, 0.04),
    // xAI Grok
    ("grok-4", 3.0, 15.0, 0.75),
    ("grok-3-mini", 0.3, 0.5, 0.075),
    ("grok-3", 3.0, 15.0, 0.75),
    ("grok-code", 0.2, 1.5, 0.02),
    ("grok", 2.0, 10.0, 0.5),
    // NVIDIA Nemotron & Meta Llama
    ("nemotron-ultra", 0.6, 1.8, 0.12),
    ("nemotron", 0.2, 0.6, 0.04),
    ("llama-4", 0.2, 0.6, 0.04),
    ("llama-3.3-70b", 0.59, 0.79, 0.12),
    ("llama-3.1-405b", 1.8, 1.8, 0.36),
    ("llama-3.1-70b", 0.52, 0.75, 0.1),
    ("llama-3", 0.2, 0.4, 0.04),
    // Mistral
    ("mistral-large", 2.0, 6.0, 0.4),
    ("devstral", 0.4, 2.0, 0.08),
    ("codestral", 0.3, 0.9, 0.06),
    ("mistral", 0.2, 0.6, 0.04),
    // Cohere Command
    ("command-a", 2.5, 10.0, 0.5),
    ("command-r-plus", 2.5, 10.0, 0.5),
    ("command-r", 0.15, 0.6, 0.03),
];

/// Estimated USD for one request. `input` includes `cached` and `cache_write`, the tokens written to the
/// prompt cache for (5 minutes, 1 hour). Anthropic bills those at 1.25x and 2x the input price; no other
/// provider in the table reports cache writes.
pub fn cost(model: &str, input: i64, output: i64, cached: i64, cache_write: (i64, i64)) -> f64 {
    let mut m = model.to_ascii_lowercase();
    if m.contains("claude") {
        m = m.replace('.', "-"); // Copilot and OpenRouter write `claude-opus-5.6`
    }
    let Some(&(id, inp, out, cache)) = PRICES.iter().find(|(id, ..)| m.contains(id)) else { return 0.0 };
    let (short, hour) = cache_write;
    let fresh = (input - cached - short - hour).max(0) as f64 + short as f64 * 1.25 + hour as f64 * 2.0;
    // Haiku 5.5 costs five times as much for the whole request once the prompt passes 100K tokens.
    // shortcut: the long-prompt rates of GPT (272K) and Gemini 3.1 Pro (200K) are left out; add them if such prompts get common.
    let tier = if id == "claude-haiku-5-5" && input > 100_000 { 5.0 } else { 1.0 };
    tier * (fresh * inp + cached.max(0) as f64 * cache + output.max(0) as f64 * out) / 1e6
}

#[cfg(test)]
mod tests {
    use super::cost;

    #[test]
    fn prices_known_models_per_million_tokens() {
        assert!((cost("claude-sonnet-5-5", 1_000_000, 0, 0, (0, 0)) - 2.0).abs() < 1e-9);
    }

    #[test]
    fn cached_input_uses_the_cache_price() {
        assert!((cost("claude-sonnet-5-5", 1_000_000, 0, 1_000_000, (0, 0)) - 0.1).abs() < 1e-9);
    }

    #[test]
    fn cache_writes_cost_more_than_fresh_input() {
        assert!((cost("claude-sonnet-5-5", 1_000_000, 0, 0, (1_000_000, 0)) - 2.5).abs() < 1e-9);
        assert!((cost("claude-sonnet-5-5", 1_000_000, 0, 0, (0, 1_000_000)) - 4.0).abs() < 1e-9);
        assert!((cost("claude-sonnet-5-5", 1_000_000, 0, 500_000, (400_000, 0)) - 1.25).abs() < 1e-9);
    }

    #[test]
    fn the_most_specific_id_wins() {
        for (model, output_price) in [
            ("gpt-5-mini", 2.0),
            ("gpt-6.3-astra", 40.0),
            ("gpt-5.5", 30.0),
            ("claude-fable-5-2", 40.0),
            ("claude-opus-4-8", 25.0),
            ("anthropic/claude-opus-5.6", 20.0),
            ("gemini-4-carbon-high", 20.0),
            ("gemini-3.5-flash-lite", 2.5),
        ] {
            assert!((cost(model, 0, 1_000_000, 0, (0, 0)) - output_price).abs() < 1e-9, "{model}");
        }
    }

    #[test]
    fn long_haiku_prompts_cost_five_times_as_much() {
        assert!((cost("claude-haiku-5-5", 100_000, 0, 0, (0, 0)) - 0.01).abs() < 1e-9);
        assert!((cost("claude-haiku-5-5", 200_000, 0, 0, (0, 0)) - 0.1).abs() < 1e-9);
    }

    #[test]
    fn unknown_models_cost_nothing() {
        assert_eq!(cost("some-new-model", 1000, 1000, 0, (0, 0)), 0.0);
    }

    #[test]
    fn prices_gemini_minimax_nemotron_and_glm_models() {
        assert!(cost("antigravity/gemini-3.8-flash-medium", 1_000_000, 500_000, 0, (0, 0)) > 1.0);
        assert!(cost("minimax-code-global/MiniMax-M2.5", 1_000_000, 500_000, 0, (0, 0)) > 0.5);
        assert!(cost("nvidia/nvidia/nemotron-3-super", 1_000_000, 500_000, 0, (0, 0)) > 0.3);
        assert!(cost("zai/glm-5", 1_000_000, 500_000, 0, (0, 0)) > 1.0);
    }
}
