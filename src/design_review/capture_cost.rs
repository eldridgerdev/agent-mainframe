//! Estimated cost of capture (plan section 7): the always-on instruction
//! rides in every main-session call's prompt, and each decision record is
//! written once and then carried by every later call. Pure: transcript
//! entries in, ledger rows out. Subagent entries never count (the
//! instruction is in the main session's context only).

use chrono::{DateTime, Utc};

use crate::token_cost::claude_usage::UsageEntry;
use crate::token_cost::cost::{TokenCounts, price};
use crate::token_cost::ledger::{
    Agent, LedgerContext, LedgerRow, Phase, Provenance, Task, estimate_tokens_from_bytes,
};
use crate::token_cost::pricing::{ModelRates, lookup_with};
use crate::token_tracking::TokenPricingConfig;

/// Bytes of the `amf decision add` call around the record's own text:
/// the command, its flag names and quoting.
const DECISION_COMMAND_OVERHEAD_BYTES: usize = 48;

/// What the rows are tagged with: each round's number and creation time,
/// oldest first. A call belongs to the newest round created at or before it;
/// calls before the first round belong to the first round, and with no rounds
/// at all to round 1. Each row keeps its round across recomputes, so a later
/// round never absorbs an earlier round's spend.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CaptureContext {
    pub rounds: Vec<(u32, DateTime<Utc>)>,
}

impl CaptureContext {
    fn round_at(&self, at: DateTime<Utc>) -> u32 {
        self.rounds
            .iter()
            .rev()
            .find(|(_, start)| *start <= at)
            .or(self.rounds.first())
            .map_or(1, |(round, _)| *round)
    }
}

/// Bytes of one decision as the agent wrote it: the command overhead plus
/// kind, title, why, each rejected option, ask and paths as stored.
pub fn decision_record_bytes(
    kind: &str,
    title: &str,
    why: &str,
    rejected: &[String],
    ask: Option<&str>,
    paths: &[String],
) -> usize {
    DECISION_COMMAND_OVERHEAD_BYTES
        + kind.len()
        + title.len()
        + why.len()
        + rejected.iter().map(String::len).sum::<usize>()
        + ask.map_or(0, str::len)
        + paths.iter().map(String::len).sum::<usize>()
}

/// Per-round, per-model totals, in first-seen order. The cost is summed per call, not priced from the
/// summed counts: a long-prompt tier is chosen by the real call's prompt
/// size, which the summed estimate says nothing about.
struct PerModel<'a> {
    fallback: &'a TokenPricingConfig,
    models: Vec<(u32, String, TokenCounts, DateTime<Utc>, f64)>,
}

impl<'a> PerModel<'a> {
    fn new(fallback: &'a TokenPricingConfig) -> Self {
        Self {
            fallback,
            models: Vec::new(),
        }
    }

    /// Add `counts` carried (or written) by the call `entry`, priced at the
    /// tier `entry`'s own prompt selects, in `round`.
    fn add(&mut self, round: u32, entry: &UsageEntry, counts: TokenCounts, at: DateTime<Utc>) {
        let cost = call_cost(
            &counts,
            entry,
            &lookup_with(&entry.model, self.fallback).rates,
        );
        match self
            .models
            .iter_mut()
            .find(|(r, m, ..)| *r == round && *m == entry.model)
        {
            Some((_, _, total, first, sum)) => {
                *total = total.plus(&counts);
                *first = (*first).min(at);
                *sum += cost;
            }
            None => self
                .models
                .push((round, entry.model.clone(), counts, at, cost)),
        }
    }
}

/// The cost of `counts` inside the call `entry`: base rates, times the
/// long-prompt multiplier when the call's real prompt was over the tier.
fn call_cost(counts: &TokenCounts, entry: &UsageEntry, rates: &ModelRates) -> f64 {
    let base = ModelRates {
        long_prompt: None,
        ..*rates
    };
    let multiplier = rates
        .long_prompt
        .filter(|tier| entry.counts.prompt_tokens() > tier.threshold_tokens)
        .map_or(1.0, |tier| tier.multiplier);
    price(counts, &base).cost_usd * multiplier
}

/// `tokens` carried in a call's prompt: cache-read priced when the call
/// itself read cache, input priced otherwise.
fn carried(tokens: u64, entry: &UsageEntry) -> TokenCounts {
    if entry.counts.cache_read.unwrap_or(0) > 0 {
        TokenCounts {
            cache_read: Some(tokens),
            ..Default::default()
        }
    } else {
        TokenCounts {
            input: Some(tokens),
            ..Default::default()
        }
    }
}

fn rows_for(per_model: PerModel, task: Task, fallback: &TokenPricingConfig) -> Vec<LedgerRow> {
    per_model
        .models
        .into_iter()
        .filter(|(_, _, counts, ..)| !counts.is_zero())
        .map(|(round, model, counts, started_at, cost)| {
            let mut row = LedgerRow::from_counts(
                LedgerContext {
                    phase: Phase::Capture,
                    task,
                    agent: Agent::Developer,
                    harness: "claude".to_string(),
                    model,
                    reasoning: String::new(),
                    round,
                    agenda_item: None,
                },
                counts,
                Provenance::Estimated,
                None,
                started_at,
                fallback,
            );
            // The per-call sum, not the summed counts' price; rates_applied
            // shows the base rates.
            let base = lookup_with(&row.model, fallback).rates;
            row.cost_usd = cost;
            row.effective_tokens =
                (base.input > 0.0).then(|| (cost * 1_000_000.0 / base.input).round() as u64);
            row.rates_applied = base;
            row
        })
        .collect()
}

/// The estimated capture rows: one `instruction-carry` row and one
/// `decision-record` row per round and model with a main-session call at or
/// after `since`. A call's tokens go to the round `ctx` gives its time, a
/// record's write to the round of its creation time. `decisions` is each
/// decision's creation time and record bytes. No calls, no rows. A row stands
/// for all that model's calls in its round, so the Usage tab's call count is
/// the number of (round, model) pairs.
pub fn capture_rows(
    entries: &[UsageEntry],
    instruction_bytes: usize,
    decisions: &[(DateTime<Utc>, usize)],
    since: DateTime<Utc>,
    ctx: &CaptureContext,
    fallback: &TokenPricingConfig,
) -> Vec<LedgerRow> {
    let mut calls: Vec<&UsageEntry> = entries
        .iter()
        .filter(|e| !e.from_subagent && e.timestamp >= since)
        .collect();
    calls.sort_by_key(|e| e.timestamp);
    if calls.is_empty() {
        return Vec::new();
    }

    let instruction_tokens = estimate_tokens_from_bytes(instruction_bytes);
    let mut instruction = PerModel::new(fallback);
    if instruction_tokens > 0 {
        for entry in &calls {
            instruction.add(
                ctx.round_at(entry.timestamp),
                entry,
                carried(instruction_tokens, entry),
                entry.timestamp,
            );
        }
    }

    let mut records = PerModel::new(fallback);
    for (created_at, bytes) in decisions {
        let tokens = estimate_tokens_from_bytes(*bytes);
        if tokens == 0 {
            continue;
        }
        // Written by the model of the last call at or before it, else the
        // first call's.
        let writer = calls
            .iter()
            .rev()
            .find(|e| e.timestamp <= *created_at)
            .unwrap_or(&calls[0]);
        records.add(
            ctx.round_at(*created_at),
            writer,
            TokenCounts {
                output: Some(tokens),
                ..Default::default()
            },
            *created_at,
        );
        for entry in calls.iter().filter(|e| e.timestamp > *created_at) {
            records.add(
                ctx.round_at(entry.timestamp),
                entry,
                carried(tokens, entry),
                entry.timestamp,
            );
        }
    }

    let mut rows = rows_for(instruction, Task::InstructionCarry, fallback);
    rows.extend(rows_for(records, Task::DecisionRecord, fallback));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, TimeZone};

    const FABLE: &str = "claude-fable-5-2";
    const HAIKU: &str = "claude-haiku-5-5";

    fn t0() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 13, 12, 0, 0).unwrap()
    }

    fn at(minutes: i64) -> DateTime<Utc> {
        t0() + Duration::minutes(minutes)
    }

    fn call(model: &str, minutes: i64, cache_read: u64, sub: bool) -> UsageEntry {
        UsageEntry {
            model: model.into(),
            timestamp: at(minutes),
            counts: TokenCounts {
                input: Some(10),
                output: Some(20),
                cache_read: Some(cache_read),
                ..Default::default()
            },
            from_subagent: sub,
        }
    }

    fn ctx() -> CaptureContext {
        CaptureContext {
            rounds: vec![(2, at(-60))],
        }
    }

    fn rows(
        entries: &[UsageEntry],
        instruction: usize,
        decisions: &[(DateTime<Utc>, usize)],
    ) -> Vec<LedgerRow> {
        capture_rows(
            entries,
            instruction,
            decisions,
            t0(),
            &ctx(),
            &TokenPricingConfig::default(),
        )
    }

    #[test]
    fn long_prompt_tier_follows_each_calls_own_prompt() {
        // Haiku's tier starts above 100K prompt tokens. 1_000 short calls
        // carry 160K instruction tokens in total, yet none is long.
        let short: Vec<UsageEntry> = (0..1_000).map(|m| call(HAIKU, m, 500, false)).collect();
        let carry = rows(&short, 640, &[]);
        let haiku = of(&carry, Task::InstructionCarry)[0];
        let base = lookup_with(HAIKU, &TokenPricingConfig::default()).rates;
        let expected = 160_000.0 * base.cache_read / 1_000_000.0;
        assert!((haiku.cost_usd - expected).abs() < 1e-9);

        // One long call carries its few tokens at the tier's rate.
        let mut long = call(HAIKU, 1, 0, false);
        long.counts.cache_read = Some(150_000);
        let carry = rows(&[long], 640, &[]);
        let tier = base.long_prompt.expect("haiku has a long-prompt tier");
        let expected = 160.0 * base.cache_read * tier.multiplier / 1_000_000.0;
        assert!((of(&carry, Task::InstructionCarry)[0].cost_usd - expected).abs() < 1e-12);
    }

    fn of(rows: &[LedgerRow], task: Task) -> Vec<&LedgerRow> {
        rows.iter().filter(|r| r.task == task).collect()
    }

    #[test]
    fn no_entries_no_rows() {
        assert!(rows(&[], 600, &[(at(1), 400)]).is_empty());
        // Only subagent and pre-`since` calls is the same as none.
        let entries = [call(HAIKU, 5, 100, true), call(FABLE, -5, 100, false)];
        assert!(rows(&entries, 600, &[]).is_empty());
    }

    #[test]
    fn instruction_splits_per_model_and_prices_cache_reads_apart_from_input() {
        // 600 bytes = 150 tokens per call.
        let entries = [
            call(FABLE, 1, 1000, false),
            call(FABLE, 2, 0, false),
            call(HAIKU, 3, 500, false),
        ];
        let out = rows(&entries, 600, &[]);
        let carry = of(&out, Task::InstructionCarry);
        assert_eq!(carry.len(), 2);
        assert!(of(&out, Task::DecisionRecord).is_empty());
        let fable = carry.iter().find(|r| r.model == FABLE).unwrap();
        assert_eq!(fable.counts.cache_read, Some(150));
        assert_eq!(fable.counts.input, Some(150));
        assert_eq!(fable.counts.output, None);
        assert_eq!(fable.started_at, at(1));
        assert_eq!(fable.provenance, Provenance::Estimated);
        assert_eq!(fable.phase, Phase::Capture);
        assert_eq!(fable.agent, Agent::Developer);
        assert_eq!(fable.round, 2);
        assert_eq!(fable.agenda_item, None);
        let haiku = carry.iter().find(|r| r.model == HAIKU).unwrap();
        assert_eq!(haiku.counts.cache_read, Some(150));
        assert_eq!(haiku.counts.input, None);
        // Fable: 150 input at $8 + 150 cache read at $0.80 per million.
        assert!(fable.cost_usd > haiku.cost_usd);
    }

    #[test]
    fn decisions_are_carried_only_by_later_calls() {
        // 400 bytes = 100 tokens; written between the second and third call.
        let entries = [
            call(FABLE, 1, 0, false),
            call(FABLE, 2, 0, false),
            call(HAIKU, 4, 10, false),
            call(HAIKU, 5, 10, false),
        ];
        let out = rows(&entries, 0, &[(at(3), 400)]);
        assert!(of(&out, Task::InstructionCarry).is_empty());
        let records = of(&out, Task::DecisionRecord);
        assert_eq!(records.len(), 2);
        let fable = records.iter().find(|r| r.model == FABLE).unwrap();
        // Written by the last call at or before it (Fable), carried by none
        // of Fable's earlier calls.
        assert_eq!(fable.counts.output, Some(100));
        assert_eq!(fable.counts.input, None);
        assert_eq!(fable.counts.cache_read, None);
        assert_eq!(fable.started_at, at(3));
        let haiku = records.iter().find(|r| r.model == HAIKU).unwrap();
        assert_eq!(haiku.counts.cache_read, Some(200));
        assert_eq!(haiku.counts.output, None);
    }

    #[test]
    fn calls_split_by_the_round_open_at_their_time() {
        // Round 1 opened at minute 2, round 2 at minute 4. The call before
        // round 1 belongs to round 1.
        let entries = [
            call(FABLE, 1, 0, false),
            call(FABLE, 3, 0, false),
            call(FABLE, 5, 0, false),
        ];
        let ctx = CaptureContext {
            rounds: vec![(1, at(2)), (2, at(4))],
        };
        let out = capture_rows(
            &entries,
            400,
            &[(at(3), 400)],
            t0(),
            &ctx,
            &TokenPricingConfig::default(),
        );
        let carry = of(&out, Task::InstructionCarry);
        let by_round = |round: u32| carry.iter().find(|r| r.round == round).unwrap();
        assert_eq!(by_round(1).counts.input, Some(200));
        assert_eq!(by_round(1).started_at, at(1));
        assert_eq!(by_round(2).counts.input, Some(100));
        assert_eq!(by_round(2).started_at, at(5));
        let records = of(&out, Task::DecisionRecord);
        let write = records.iter().find(|r| r.round == 1).unwrap();
        assert_eq!(write.counts.output, Some(100));
        let carried = records.iter().find(|r| r.round == 2).unwrap();
        assert_eq!(carried.counts.input, Some(100));
        assert_eq!(carried.counts.output, None);
    }

    #[test]
    fn decision_before_every_call_is_written_by_the_first_calls_model() {
        let entries = [call(HAIKU, 5, 0, false)];
        let out = rows(&entries, 0, &[(at(1), 40)]);
        let records = of(&out, Task::DecisionRecord);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].model, HAIKU);
        assert_eq!(records[0].counts.output, Some(10));
        // Carried by the one later call, as input (no cache read).
        assert_eq!(records[0].counts.input, Some(10));
    }

    #[test]
    fn subagents_and_calls_before_since_are_ignored() {
        let entries = [
            call(HAIKU, 2, 100, true),
            call(FABLE, -3, 100, false),
            call(FABLE, 2, 100, false),
        ];
        let out = rows(&entries, 400, &[(at(1), 400)]);
        assert!(out.iter().all(|r| r.model == FABLE));
        let carry = of(&out, Task::InstructionCarry);
        assert_eq!(carry.len(), 1);
        assert_eq!(carry[0].counts.cache_read, Some(100));
    }

    #[test]
    fn unknown_model_is_priced_with_the_fallback_and_flagged() {
        let entries = [call("mystery-1", 1, 0, false)];
        let out = rows(&entries, 400, &[]);
        assert!(out[0].price_assumed);
    }

    #[test]
    fn record_bytes_count_every_stored_field() {
        let bytes = decision_record_bytes(
            "tradeoff",
            "ab",
            "cde",
            &["f".into(), "gh".into()],
            Some("ijkl"),
            &["m".into()],
        );
        assert_eq!(
            bytes,
            DECISION_COMMAND_OVERHEAD_BYTES + 8 + 2 + 3 + 3 + 4 + 1
        );
    }
}
