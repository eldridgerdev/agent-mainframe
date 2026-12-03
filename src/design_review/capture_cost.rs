//! Estimated cost of capture (plan section 7): the always-on instruction
//! rides in every main-session call's prompt, and each decision record is
//! written once and then carried by every later call. Pure: transcript
//! entries in, ledger rows out. Subagent entries never count (the
//! instruction is in the main session's context only).

use chrono::{DateTime, Utc};

use crate::token_cost::claude_usage::UsageEntry;
use crate::token_cost::cost::TokenCounts;
use crate::token_cost::ledger::{
    Agent, LedgerContext, LedgerRow, Phase, Provenance, Task, estimate_tokens_from_bytes,
};
use crate::token_tracking::TokenPricingConfig;

/// Bytes of the `amf decision add` call around the record's own text:
/// the command, its flag names and quoting.
const DECISION_COMMAND_OVERHEAD_BYTES: usize = 48;

/// What the rows are tagged with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureContext {
    pub round: u32,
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

/// Token counts per model, in first-seen order.
struct PerModel {
    models: Vec<(String, TokenCounts, DateTime<Utc>)>,
}

impl PerModel {
    fn new() -> Self {
        Self { models: Vec::new() }
    }

    fn add(&mut self, model: &str, counts: TokenCounts, at: DateTime<Utc>) {
        match self.models.iter_mut().find(|(m, _, _)| m == model) {
            Some((_, total, first)) => {
                *total = total.plus(&counts);
                *first = (*first).min(at);
            }
            None => self.models.push((model.to_string(), counts, at)),
        }
    }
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

fn rows_for(
    per_model: PerModel,
    task: Task,
    ctx: CaptureContext,
    fallback: &TokenPricingConfig,
) -> Vec<LedgerRow> {
    per_model
        .models
        .into_iter()
        .filter(|(_, counts, _)| !counts.is_zero())
        .map(|(model, counts, started_at)| {
            LedgerRow::from_counts(
                LedgerContext {
                    phase: Phase::Capture,
                    task,
                    agent: Agent::Developer,
                    harness: "claude".to_string(),
                    model,
                    reasoning: String::new(),
                    round: ctx.round,
                    agenda_item: None,
                },
                counts,
                Provenance::Estimated,
                None,
                started_at,
                fallback,
            )
        })
        .collect()
}

/// The estimated capture rows: one `instruction-carry` row and one
/// `decision-record` row per model that made a main-session call at or after
/// `since`. `decisions` is each decision's creation time and record bytes. No
/// calls, no rows. A row stands for all that model's calls, so the Usage
/// tab's call count is the number of models.
pub fn capture_rows(
    entries: &[UsageEntry],
    instruction_bytes: usize,
    decisions: &[(DateTime<Utc>, usize)],
    since: DateTime<Utc>,
    ctx: CaptureContext,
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
    let mut instruction = PerModel::new();
    if instruction_tokens > 0 {
        for entry in &calls {
            instruction.add(
                &entry.model,
                carried(instruction_tokens, entry),
                entry.timestamp,
            );
        }
    }

    let mut records = PerModel::new();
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
            &writer.model,
            TokenCounts {
                output: Some(tokens),
                ..Default::default()
            },
            *created_at,
        );
        for entry in calls.iter().filter(|e| e.timestamp > *created_at) {
            records.add(&entry.model, carried(tokens, entry), entry.timestamp);
        }
    }

    let mut rows = rows_for(instruction, Task::InstructionCarry, ctx, fallback);
    rows.extend(rows_for(records, Task::DecisionRecord, ctx, fallback));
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
        CaptureContext { round: 2 }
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
            ctx(),
            &TokenPricingConfig::default(),
        )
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
