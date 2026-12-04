//! L3 of the question ladder: asking the developer, the feature's own live
//! agent session. Pure: the cost preview from the session's transcript
//! entries, and the text pasted into the session. The App glue is in
//! `crate::app::design_review::developer`.
//!
//! The developer's context is large and mostly cached, so the preview depends
//! on whether Anthropic's prompt cache is still warm: a warm ask re-reads the
//! context at the cache-read rate, a cold one writes it again.

use std::time::Duration;

use chrono::{DateTime, Utc};

use crate::token_cost::claude_usage::UsageEntry;
use crate::token_cost::cost::{TokenCounts, price};
use crate::token_cost::pricing::lookup_with;
use crate::token_tracking::{TokenPricingConfig, format_dollar_cost, format_token_count};

use super::record::truncate_chars;

/// Reply tokens assumed by the preview: one short line per question.
pub const DEVELOPER_REPLY_ESTIMATE: u64 = 800;

/// The most questions one ask carries.
pub const MAX_BATCH: usize = 10;

/// Longest question text pasted to the developer.
pub const QUESTION_CAP: usize = 400;

/// How long a default (5 minute) cache write stays warm.
const CACHE_TTL_5M: Duration = Duration::from_secs(5 * 60);
/// How long an extended (1 hour) cache write stays warm.
const CACHE_TTL_1H: Duration = Duration::from_secs(60 * 60);

/// What asking the developer is expected to cost.
#[derive(Debug, Clone, PartialEq)]
pub enum DeveloperEstimate {
    /// No usable transcript entry: the session has no transcript yet.
    Unknown,
    Known {
        model: String,
        /// Tokens of context the next call will carry.
        context_tokens: u64,
        /// The cache is still warm, so the ask is priced at cache-read.
        warm: bool,
        /// Estimated dollars at the current cache state.
        now_usd: f64,
        /// Estimated dollars if the cache has expired.
        cold_usd: f64,
        price_assumed: bool,
    },
}

/// Estimate asking the developer a prompt of `prompt_tokens` tokens, given
/// the session's transcript `entries` (the whole transcript is fine; only
/// the latest main-thread call matters).
pub fn estimate_developer_ask(
    entries: &[UsageEntry],
    now: DateTime<Utc>,
    prompt_tokens: u64,
    fallback: &TokenPricingConfig,
) -> DeveloperEstimate {
    let Some(last) = entries
        .iter()
        .filter(|e| !e.from_subagent)
        .max_by_key(|e| e.timestamp)
    else {
        return DeveloperEstimate::Unknown;
    };
    let get = |v: Option<u64>| v.unwrap_or(0);
    let context = get(last.counts.input)
        .saturating_add(get(last.counts.cache_read))
        .saturating_add(get(last.counts.cache_write_5m))
        .saturating_add(get(last.counts.cache_write_1h));
    let used_1h = get(last.counts.cache_write_1h) > 0;
    let ttl = if used_1h { CACHE_TTL_1H } else { CACHE_TTL_5M };
    let age = now.signed_duration_since(last.timestamp);
    let warm = age.to_std().map_or(true, |age| age < ttl);

    let model = lookup_with(&last.model, fallback);
    let base = TokenCounts {
        input: Some(prompt_tokens),
        output: Some(DEVELOPER_REPLY_ESTIMATE),
        ..Default::default()
    };
    let warm_counts = TokenCounts {
        cache_read: Some(context),
        ..base
    };
    let cold_counts = if used_1h {
        TokenCounts {
            cache_write_1h: Some(context),
            ..base
        }
    } else {
        TokenCounts {
            cache_write_5m: Some(context),
            ..base
        }
    };
    let warm_usd = price(&warm_counts, &model.rates).cost_usd;
    let cold_usd = price(&cold_counts, &model.rates).cost_usd;
    DeveloperEstimate::Known {
        model: last.model.clone(),
        context_tokens: context,
        warm,
        now_usd: if warm { warm_usd } else { cold_usd },
        cold_usd,
        price_assumed: model.price_assumed,
    }
}

impl DeveloperEstimate {
    /// The confirm line for an ask of `questions` questions.
    pub fn summary(&self, questions: usize) -> String {
        let head = format!("Ask the developer (L3), {questions} question(s)");
        match self {
            DeveloperEstimate::Unknown => {
                format!("{head} · cost unknown: no transcript for this session yet")
            }
            DeveloperEstimate::Known {
                model,
                context_tokens,
                warm,
                now_usd,
                cold_usd,
                price_assumed,
            } => {
                let cache = if *warm {
                    format!(
                        "cache warm; {} once it expires",
                        format_dollar_cost(*cold_usd)
                    )
                } else {
                    "cache expired".to_string()
                };
                let assumed = if *price_assumed {
                    " (price assumed)"
                } else {
                    ""
                };
                format!(
                    "{head}: {model} · context ~{} · est. {} {}{assumed}",
                    format_token_count(*context_tokens),
                    format_dollar_cost(*now_usd),
                    if *warm {
                        format!("now ({cache})")
                    } else {
                        format!("({cache})")
                    },
                )
            }
        }
    }
}

/// One question for the developer: its label, the bracketed tag (see
/// `brief::item_tag`) and the reviewer's question.
pub type DeveloperQuestion = (String, String, String);

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The text pasted into the developer's session. Always inline: at most
/// [`MAX_BATCH`] questions of [`QUESTION_CAP`] chars each.
pub fn developer_questions_text(round: i64, questions: &[DeveloperQuestion]) -> String {
    let mut text = format!(
        "Design review round {round}: the reviewer has {} question(s) for you. \
         Answer each in one line; do not change code for these.\n\n",
        questions.len()
    );
    for (label, tag, question) in questions {
        let (question, _) = truncate_chars(&one_line(question), QUESTION_CAP);
        text.push_str(&format!("{label} [{}] {question}\n", one_line(tag)));
    }
    text.push_str("\nReply once per question:\n");
    for (label, _, _) in questions {
        text.push_str(&format!(
            "  amf review reply {label} --answer \"<answer>\"\n"
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(h: u32, m: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 13, h, m, 0).unwrap()
    }

    fn entry(model: &str, time: DateTime<Utc>, counts: TokenCounts, sub: bool) -> UsageEntry {
        UsageEntry {
            model: model.into(),
            timestamp: time,
            counts,
            from_subagent: sub,
        }
    }

    fn big() -> TokenCounts {
        TokenCounts {
            input: Some(10_000),
            output: Some(500),
            cache_read: Some(290_000),
            ..Default::default()
        }
    }

    fn known(e: &DeveloperEstimate) -> (bool, f64, f64, u64) {
        match e {
            DeveloperEstimate::Known {
                warm,
                now_usd,
                cold_usd,
                context_tokens,
                ..
            } => (*warm, *now_usd, *cold_usd, *context_tokens),
            DeveloperEstimate::Unknown => panic!("expected a known estimate"),
        }
    }

    #[test]
    fn a_warm_cache_is_priced_at_cache_read() {
        let entries = [entry("claude-fable-5-2", at(10, 0), big(), false)];
        let est =
            estimate_developer_ask(&entries, at(10, 3), 1_000, &TokenPricingConfig::default());
        let (warm, now, cold, context) = known(&est);
        assert!(warm);
        assert_eq!(context, 300_000);
        // 300k read at $0.80/M + 1k in at $8/M + 800 out at $40/M.
        assert!((now - (0.24 + 0.008 + 0.032)).abs() < 1e-9, "{now}");
        // Cold: 300k written at $10/M instead.
        assert!((cold - (3.0 + 0.008 + 0.032)).abs() < 1e-9, "{cold}");
        assert_eq!(
            est.summary(2),
            "Ask the developer (L3), 2 question(s): claude-fable-5-2 · context ~300.0k · \
             est. $0.28 now (cache warm; $3.04 once it expires)"
        );
    }

    #[test]
    fn an_expired_cache_is_priced_as_a_write() {
        let entries = [entry("claude-fable-5-2", at(10, 0), big(), false)];
        let est =
            estimate_developer_ask(&entries, at(10, 5), 1_000, &TokenPricingConfig::default());
        let (warm, now, cold, _) = known(&est);
        assert!(!warm);
        assert_eq!(now, cold);
        assert_eq!(
            est.summary(1),
            "Ask the developer (L3), 1 question(s): claude-fable-5-2 · context ~300.0k · \
             est. $3.04 (cache expired)"
        );
    }

    #[test]
    fn a_one_hour_write_stays_warm_for_an_hour_and_is_rewritten_at_that_rate() {
        let counts = TokenCounts {
            cache_write_1h: Some(50_000),
            cache_read: Some(250_000),
            ..Default::default()
        };
        let entries = [entry("claude-fable-5-2", at(10, 0), counts, false)];
        let fallback = TokenPricingConfig::default();
        let warm = estimate_developer_ask(&entries, at(10, 59), 0, &fallback);
        assert!(known(&warm).0);
        let cold = estimate_developer_ask(&entries, at(11, 0), 0, &fallback);
        let (is_warm, now, _, context) = known(&cold);
        assert!(!is_warm);
        assert_eq!(context, 300_000);
        // 300k written at the 1h rate ($16/M) + 800 out at $40/M.
        assert!((now - (4.8 + 0.032)).abs() < 1e-9, "{now}");
    }

    #[test]
    fn no_transcript_entry_is_unknown() {
        let est = estimate_developer_ask(&[], at(10, 0), 10, &TokenPricingConfig::default());
        assert_eq!(est, DeveloperEstimate::Unknown);
        assert_eq!(
            est.summary(2),
            "Ask the developer (L3), 2 question(s) · cost unknown: no transcript for this \
             session yet"
        );
    }

    #[test]
    fn subagent_entries_never_set_the_context() {
        let main = entry("claude-fable-5-2", at(9, 0), big(), false);
        let sub = entry(
            "claude-haiku-5-5",
            at(10, 0),
            TokenCounts {
                input: Some(5),
                ..Default::default()
            },
            true,
        );
        let est = estimate_developer_ask(
            &[main.clone(), sub.clone()],
            at(9, 1),
            0,
            &TokenPricingConfig::default(),
        );
        assert_eq!(known(&est).3, 300_000);
        // Only a subagent: nothing to base the preview on.
        assert_eq!(
            estimate_developer_ask(&[sub], at(9, 1), 0, &TokenPricingConfig::default()),
            DeveloperEstimate::Unknown
        );
    }

    #[test]
    fn an_unknown_model_says_the_price_is_assumed() {
        let entries = [entry("mystery-model", at(10, 0), big(), false)];
        let est = estimate_developer_ask(&entries, at(10, 1), 0, &TokenPricingConfig::default());
        assert!(est.summary(1).ends_with(" (price assumed)"));
    }

    #[test]
    fn the_text_lists_each_question_and_its_reply_command() {
        let long = "why ".repeat(300);
        let text = developer_questions_text(
            1,
            &[
                (
                    "Q3".into(),
                    "Decision 4: Outbox file".into(),
                    "Why not one table\nper review?".into(),
                ),
                (
                    "Q4".into(),
                    "unexplained: new dependency `ulid`".into(),
                    long,
                ),
            ],
        );
        assert!(text.starts_with(
            "Design review round 1: the reviewer has 2 question(s) for you. Answer each in one \
             line; do not change code for these.\n\n\
             Q3 [Decision 4: Outbox file] Why not one table per review?\n\
             Q4 [unexplained: new dependency `ulid`] why why"
        ));
        assert!(text.contains("\nReply once per question:\n"));
        assert!(text.ends_with(
            "  amf review reply Q3 --answer \"<answer>\"\n  amf review reply Q4 --answer \"<answer>\"\n"
        ));
        let q4 = text.lines().find(|l| l.starts_with("Q4")).unwrap();
        let body = q4.split("] ").nth(1).unwrap();
        assert_eq!(body.chars().count(), QUESTION_CAP);
        assert!(body.ends_with('…'));
    }
}
