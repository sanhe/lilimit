//! API-equivalent prices for the models Codex and Claude Code write to their
//! local session logs. Subscriptions are not billed this way; the numbers only
//! answer "what would these tokens have cost through the API?".
//!
//! All rates are US dollars per million tokens, as published on
//! <https://developers.openai.com/api/docs/pricing> and
//! <https://platform.claude.com/docs/en/about-claude/pricing>.

use chrono::NaiveDate;

const PER_MILLION: f64 = 1_000_000.0;

/// A Codex request with more input than this is billed at long-context rates
/// in full, for every model that has them.
pub const CODEX_LONG_CONTEXT_TOKENS: i64 = 272_000;

/// Token counts of Codex requests. `input` already contains `cached` and
/// `cache_write`, which is how the OpenAI API reports it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CodexTokens {
    pub input: i64,
    pub cached: i64,
    pub cache_write: i64,
    pub output: i64,
}

/// Token counts of one Claude request. The four input counters do not overlap.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClaudeTokens {
    pub input: i64,
    pub cache_read: i64,
    pub cache_write_5m: i64,
    pub cache_write_1h: i64,
    pub output: i64,
}

impl ClaudeTokens {
    pub fn prompt_tokens(self) -> i64 {
        self.input
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write_5m)
            .saturating_add(self.cache_write_1h)
    }

    pub fn total(self) -> i64 {
        self.prompt_tokens().saturating_add(self.output)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct CodexRates {
    input: f64,
    cached: Option<f64>,
    cache_write: Option<f64>,
    output: f64,
    /// Output rate above [`CODEX_LONG_CONTEXT_TOKENS`]. Input-side rates double
    /// for the same request.
    long_output: Option<f64>,
}

fn flat(input: f64, cached: Option<f64>, output: f64) -> CodexRates {
    CodexRates {
        input,
        cached,
        cache_write: None,
        output,
        long_output: None,
    }
}

fn long(input: f64, cached: Option<f64>, output: f64, long_output: f64) -> CodexRates {
    CodexRates {
        input,
        cached,
        cache_write: None,
        output,
        long_output: Some(long_output),
    }
}

/// GPT-5.6 and later also bill cache writes, at 1.25x the input rate.
fn long_with_writes(input: f64, cached: f64, output: f64, long_output: f64) -> CodexRates {
    CodexRates {
        cache_write: Some(input * 1.25),
        ..long(input, Some(cached), output, long_output)
    }
}

fn codex_rates(model: &str) -> Option<CodexRates> {
    let rates = match model {
        "gpt-5" | "gpt-5-codex" | "gpt-5.1" | "gpt-5.1-codex" | "gpt-5.1-codex-max" => {
            flat(1.25, Some(0.125), 10.0)
        }
        "gpt-5-mini" | "gpt-5.1-codex-mini" => flat(0.25, Some(0.025), 2.0),
        "gpt-5-nano" => flat(0.05, Some(0.005), 0.4),
        "gpt-5-pro" => flat(15.0, None, 120.0),
        "gpt-5.2" | "gpt-5.2-codex" | "gpt-5.3-codex" => flat(1.75, Some(0.175), 14.0),
        "gpt-5.2-pro" => flat(21.0, None, 168.0),
        "gpt-5.3-codex-spark" => flat(0.0, Some(0.0), 0.0),
        "gpt-5.4" => long(2.5, Some(0.25), 15.0, 22.5),
        "gpt-5.4-mini" => flat(0.75, Some(0.075), 4.5),
        "gpt-5.4-nano" => flat(0.2, Some(0.02), 1.25),
        "gpt-5.4-pro" | "gpt-5.5-pro" => long(30.0, None, 180.0, 270.0),
        "gpt-5.5" => long(5.0, Some(0.5), 30.0, 45.0),
        "gpt-5.5-cyber" => flat(12.5, Some(1.25), 75.0),
        "gpt-5.6-cyber" => CodexRates {
            cache_write: Some(15.625),
            ..flat(12.5, Some(1.25), 75.0)
        },
        "gpt-5.6-sol" => long_with_writes(4.0, 0.4, 20.0, 30.0),
        "gpt-5.6-terra" => long_with_writes(2.0, 0.2, 12.0, 18.0),
        "gpt-5.6-luna" => long_with_writes(0.2, 0.02, 1.2, 1.8),
        "gpt-6-astra" => long_with_writes(10.0, 1.0, 50.0, 75.0),
        "gpt-6.2-astra" | "gpt-6.3-astra" => long_with_writes(8.0, 0.4, 40.0, 60.0),
        "gpt-6-sol" => long_with_writes(2.0, 0.2, 10.0, 15.0),
        "gpt-6.1-sol" | "gpt-6.2-sol" => long_with_writes(2.0, 0.1, 10.0, 15.0),
        "gpt-6.1-terra" => long_with_writes(1.0, 0.05, 5.0, 7.5),
        "gpt-6-luna" => long_with_writes(0.1, 0.01, 0.5, 0.75),
        _ => return None,
    };
    Some(rates)
}

fn codex_rates_on(model: &str, day: NaiveDate) -> Option<CodexRates> {
    let before = |year, month, date| {
        NaiveDate::from_ymd_opt(year, month, date).is_some_and(|cutoff| day < cutoff)
    };
    match model {
        "gpt-5.6-sol" if before(2026, 8, 21) => Some(long_with_writes(5.0, 0.5, 30.0, 45.0)),
        "gpt-5.6-terra" if before(2026, 7, 30) => Some(long_with_writes(2.5, 0.25, 15.0, 22.5)),
        "gpt-5.6-luna" if before(2026, 7, 30) => Some(long_with_writes(1.0, 0.1, 6.0, 9.0)),
        // Automatic approval reviews stopped counting against plans on
        // 2026-10-06. Earlier reviews have no published price.
        "codex-auto-review" if !before(2026, 10, 6) => Some(flat(0.0, Some(0.0), 0.0)),
        _ => codex_rates(model),
    }
}

/// Cost of Codex tokens that all fell on the same side of the long-context
/// threshold. `None` means the model has no known price.
pub fn codex_cost_usd(
    model: &str,
    tokens: CodexTokens,
    long_context: bool,
    day: NaiveDate,
) -> Option<f64> {
    let rates = codex_rates_on(model, day)?;
    let input = tokens.input.max(0);
    let cached = tokens.cached.clamp(0, input);
    let cache_write = tokens.cache_write.clamp(0, input - cached);
    let plain = input - cached - cache_write;
    let input_side = plain as f64 * rates.input
        + cached as f64 * rates.cached.unwrap_or(rates.input)
        + cache_write as f64 * rates.cache_write.unwrap_or(rates.input);
    let output = tokens.output.max(0) as f64;
    let total = match rates.long_output {
        Some(long_output) if long_context => input_side * 2.0 + output * long_output,
        _ => input_side + output * rates.output,
    };
    Some(total / PER_MILLION)
}

pub fn normalize_codex_model(raw: &str) -> String {
    let model = raw.trim();
    let model = model.strip_prefix("openai/").unwrap_or(model);
    let alias = match model {
        "gpt-5.6" | "gpt-daybreak-blue-latest" => Some("gpt-5.6-sol"),
        "gpt-reserve" => Some("gpt-5.6-luna"),
        "gpt-daybreak-red-latest" => Some("gpt-5.6-cyber"),
        _ => None,
    };
    if let Some(alias) = alias {
        return alias.to_string();
    }
    if codex_rates(model).is_none() {
        if let Some(base) = strip_dashed_date(model).filter(|base| codex_rates(base).is_some()) {
            return base.to_string();
        }
    }
    model.to_string()
}

/// Drops a trailing `-YYYY-MM-DD`.
fn strip_dashed_date(model: &str) -> Option<&str> {
    let start = model.len().checked_sub(11)?;
    let suffix = model.get(start..)?.as_bytes();
    let matches = suffix.iter().enumerate().all(|(index, byte)| match index {
        0 | 5 | 8 => *byte == b'-',
        _ => byte.is_ascii_digit(),
    });
    matches.then_some(&model[..start])
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct ClaudeRates {
    input: f64,
    cache_write_5m: f64,
    cache_write_1h: f64,
    cache_read: f64,
    output: f64,
}

/// Claude cache writes cost 1.25x input for five minutes and 2x for an hour.
fn claude(input: f64, cache_read: f64, output: f64) -> ClaudeRates {
    ClaudeRates {
        input,
        cache_write_5m: input * 1.25,
        cache_write_1h: input * 2.0,
        cache_read,
        output,
    }
}

struct ClaudePricing {
    rates: ClaudeRates,
    /// Prompt size above which the whole request moves to other rates.
    long_context: Option<(i64, ClaudeRates)>,
    /// Price multiplier for requests that ran in fast mode.
    fast_multiplier: f64,
}

fn claude_pricing(model: &str) -> Option<ClaudePricing> {
    let standard = |rates| ClaudePricing {
        rates,
        long_context: None,
        fast_multiplier: 1.0,
    };
    let with_fast_mode = |rates| ClaudePricing {
        rates,
        long_context: None,
        fast_multiplier: 2.0,
    };
    let pricing = match model {
        "claude-fable-5-2" | "claude-mythos-5-2" => with_fast_mode(claude(8.0, 0.2, 40.0)),
        "claude-fable-5-1" | "claude-mythos-5-1" => standard(claude(10.0, 0.25, 50.0)),
        "claude-fable-5" | "claude-mythos-5" => standard(claude(10.0, 1.0, 50.0)),
        "claude-opus-5-6" | "claude-opus-5-5" => with_fast_mode(claude(4.0, 0.2, 20.0)),
        "claude-opus-5" => with_fast_mode(claude(5.0, 0.5, 25.0)),
        "claude-opus-4-8" | "claude-opus-4-7" | "claude-opus-4-6" | "claude-opus-4-5" => {
            standard(claude(5.0, 0.5, 25.0))
        }
        "claude-opus-4-1" | "claude-opus-4" => standard(claude(15.0, 1.5, 75.0)),
        "claude-sonnet-5-6" | "claude-sonnet-5-5" => standard(claude(2.0, 0.1, 10.0)),
        "claude-sonnet-5" => standard(claude(2.0, 0.2, 10.0)),
        "claude-sonnet-4-6" => standard(claude(3.0, 0.3, 15.0)),
        "claude-sonnet-4-5" | "claude-sonnet-4" => ClaudePricing {
            long_context: Some((200_000, claude(6.0, 0.6, 22.5))),
            ..standard(claude(3.0, 0.3, 15.0))
        },
        "claude-haiku-5-5" => ClaudePricing {
            long_context: Some((100_000, claude(0.5, 0.05, 2.5))),
            ..standard(claude(0.1, 0.01, 0.5))
        },
        "claude-haiku-4-5" => standard(claude(1.0, 0.1, 5.0)),
        _ => return None,
    };
    Some(pricing)
}

/// Cost of one Claude request. `None` means the model has no known price.
pub fn claude_cost_usd(model: &str, tokens: ClaudeTokens, fast: bool) -> Option<f64> {
    let pricing = claude_pricing(model)?;
    let rates = match pricing.long_context {
        Some((threshold, rates)) if tokens.prompt_tokens() > threshold => rates,
        _ => pricing.rates,
    };
    let multiplier = if fast { pricing.fast_multiplier } else { 1.0 };
    let total = tokens.input.max(0) as f64 * rates.input
        + tokens.cache_read.max(0) as f64 * rates.cache_read
        + tokens.cache_write_5m.max(0) as f64 * rates.cache_write_5m
        + tokens.cache_write_1h.max(0) as f64 * rates.cache_write_1h
        + tokens.output.max(0) as f64 * rates.output;
    Some(total * multiplier / PER_MILLION)
}

/// Reduces the Anthropic, Bedrock, and Vertex spellings of a model to one id.
pub fn normalize_claude_model(raw: &str) -> String {
    let mut model = raw.trim();
    // Bedrock: `us.anthropic.claude-…-v1:0`.
    if let Some(start) = model.rfind("claude-") {
        if start > 0 && model[..start].ends_with(['.', '/']) {
            model = &model[start..];
        }
    }
    // Vertex: `claude-…@20260101`. Claude Code: `claude-…[1m]`.
    if let Some(end) = model.find(['@', '[']) {
        model = &model[..end];
    }
    if let Some(base) = strip_bedrock_version(model) {
        model = base;
    }
    if let Some(base) = strip_compact_date(model).filter(|base| claude_pricing(base).is_some()) {
        model = base;
    }
    model.to_string()
}

/// Drops a trailing `-v1:0`.
fn strip_bedrock_version(model: &str) -> Option<&str> {
    let (base, version) = model.rsplit_once("-v")?;
    let (major, minor) = version.split_once(':')?;
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    (digits(major) && digits(minor)).then_some(base)
}

/// Drops a trailing `-YYYYMMDD`.
fn strip_compact_date(model: &str) -> Option<&str> {
    let (base, date) = model.rsplit_once('-')?;
    (date.len() == 8 && date.bytes().all(|byte| byte.is_ascii_digit())).then_some(base)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(year: i32, month: u32, date: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, date).unwrap()
    }

    fn assert_cost(actual: Option<f64>, expected: f64) {
        let actual = actual.expect("priced");
        assert!(
            (actual - expected).abs() < 1e-9,
            "cost {actual} != {expected}"
        );
    }

    const MILLION_EACH: ClaudeTokens = ClaudeTokens {
        input: 1_000_000,
        cache_read: 1_000_000,
        cache_write_5m: 1_000_000,
        cache_write_1h: 1_000_000,
        output: 1_000_000,
    };

    #[test]
    fn prices_current_claude_models_per_token_kind() {
        assert_cost(
            claude_cost_usd("claude-opus-5-6", MILLION_EACH, false),
            4.0 + 0.2 + 5.0 + 8.0 + 20.0,
        );
        assert_cost(
            claude_cost_usd("claude-fable-5-2", MILLION_EACH, false),
            8.0 + 0.2 + 10.0 + 16.0 + 40.0,
        );
        assert_cost(
            claude_cost_usd("claude-sonnet-5-6", MILLION_EACH, false),
            2.0 + 0.1 + 2.5 + 4.0 + 10.0,
        );
        assert_cost(
            claude_cost_usd("claude-haiku-4-5", MILLION_EACH, false),
            1.0 + 0.1 + 1.25 + 2.0 + 5.0,
        );
    }

    #[test]
    fn fast_mode_doubles_only_models_that_offer_it() {
        let tokens = ClaudeTokens {
            output: 1_000_000,
            ..ClaudeTokens::default()
        };
        assert_cost(claude_cost_usd("claude-opus-5-6", tokens, true), 40.0);
        assert_cost(claude_cost_usd("claude-sonnet-5-6", tokens, true), 10.0);
    }

    #[test]
    fn long_claude_prompts_move_the_whole_request_to_the_higher_rate() {
        let at_limit = ClaudeTokens {
            input: 50_000,
            cache_read: 50_000,
            ..ClaudeTokens::default()
        };
        assert_cost(
            claude_cost_usd("claude-haiku-5-5", at_limit, false),
            0.05 * 0.1 + 0.05 * 0.01,
        );
        let above_limit = ClaudeTokens {
            cache_read: 50_001,
            output: 1_000,
            ..at_limit
        };
        assert_cost(
            claude_cost_usd("claude-haiku-5-5", above_limit, false),
            0.05 * 0.5 + 0.050_001 * 0.05 + 0.001 * 2.5,
        );
        // Sonnet 4.6 has one rate for its whole context window.
        let large = ClaudeTokens {
            input: 900_000,
            ..ClaudeTokens::default()
        };
        assert_cost(claude_cost_usd("claude-sonnet-4-6", large, false), 2.7);
        assert_cost(claude_cost_usd("claude-sonnet-4-5", large, false), 5.4);
    }

    #[test]
    fn unknown_models_have_no_cost() {
        assert!(claude_cost_usd("claude-some-future-model", MILLION_EACH, false).is_none());
        assert!(
            codex_cost_usd("gpt-99", CodexTokens::default(), false, day(2026, 12, 25)).is_none()
        );
    }

    #[test]
    fn codex_cached_and_written_tokens_are_part_of_the_input() {
        let tokens = CodexTokens {
            input: 1_000_000,
            cached: 600_000,
            cache_write: 100_000,
            output: 100_000,
        };
        assert_cost(
            codex_cost_usd("gpt-6.3-astra", tokens, false, day(2026, 12, 25)),
            0.3 * 8.0 + 0.6 * 0.4 + 0.1 * 10.0 + 0.1 * 40.0,
        );
        assert_cost(
            codex_cost_usd("gpt-6.3-astra", tokens, true, day(2026, 12, 25)),
            2.0 * (0.3 * 8.0 + 0.6 * 0.4 + 0.1 * 10.0) + 0.1 * 60.0,
        );
    }

    #[test]
    fn codex_prices_follow_the_day_of_use() {
        let million = CodexTokens {
            input: 1_000_000,
            ..CodexTokens::default()
        };
        assert_cost(
            codex_cost_usd("gpt-5.6-terra", million, false, day(2026, 7, 29)),
            2.5,
        );
        assert_cost(
            codex_cost_usd("gpt-5.6-terra", million, false, day(2026, 7, 30)),
            2.0,
        );
        assert_cost(
            codex_cost_usd("gpt-5.6-sol", million, false, day(2026, 8, 20)),
            5.0,
        );
        assert_cost(
            codex_cost_usd("gpt-5.6-sol", million, false, day(2026, 8, 21)),
            4.0,
        );
        assert!(codex_cost_usd("codex-auto-review", million, false, day(2026, 10, 5)).is_none());
        assert_cost(
            codex_cost_usd("codex-auto-review", million, false, day(2026, 10, 6)),
            0.0,
        );
    }

    #[test]
    fn normalizes_model_spellings() {
        assert_eq!(normalize_codex_model(" openai/gpt-5.6 "), "gpt-5.6-sol");
        assert_eq!(normalize_codex_model("gpt-5.4-2026-03-05"), "gpt-5.4");
        assert_eq!(
            normalize_codex_model("gpt-99-2026-03-05"),
            "gpt-99-2026-03-05"
        );
        assert_eq!(normalize_codex_model("gpt-reserve"), "gpt-5.6-luna");
        assert_eq!(
            normalize_claude_model("us.anthropic.claude-opus-4-5-20251101-v1:0"),
            "claude-opus-4-5"
        );
        assert_eq!(
            normalize_claude_model("claude-opus-4-20250514"),
            "claude-opus-4"
        );
        assert_eq!(
            normalize_claude_model("claude-haiku-4-5@20251001"),
            "claude-haiku-4-5"
        );
        assert_eq!(
            normalize_claude_model("claude-opus-5-6[1m]"),
            "claude-opus-5-6"
        );
        assert_eq!(
            normalize_claude_model("claude-novel-20270101"),
            "claude-novel-20270101"
        );
    }
}
