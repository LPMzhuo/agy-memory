//! Codex-style Phase 2 memory selection and cold-memory pruning policy.
//!
//! Mirrors the selection rules documented in `openai/codex` `codex-rs/memories/README.md`:
//! - Filters out memories whose `last_usage` (falling back to `generated_at` when never used)
//!   is older than `max_unused_days` (default 30 days).
//! - Ranks eligible memories by `usage_count` desc, then effective activity timestamp
//!   (`last_usage.unwrap_or(generated_at)`) desc, then `source_updated_at` desc, then
//!   `thread_id` asc as a deterministic tie-breaker.
//! - Retains at most `max_selected` records; expired or overflow entries are returned in
//!   `pruned` so Phase 2 can demote them from Markdown handbooks (never from Engram DB).

use crate::phase1_output::Stage1Record;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

pub const DEFAULT_MAX_UNUSED_DAYS: u32 = 30;
pub const DEFAULT_GLOBAL_MAX_UNUSED_DAYS: u32 = 180;
pub const DEFAULT_MAX_SELECTED: usize = 64;

/// Tunable limits for Phase 2 input selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectionPolicy {
    pub max_selected: usize,
    pub max_unused_days: u32,
}

impl Default for SelectionPolicy {
    fn default() -> Self {
        Self {
            max_selected: DEFAULT_MAX_SELECTED,
            max_unused_days: DEFAULT_MAX_UNUSED_DAYS,
        }
    }
}

/// Why a stage-1 record was excluded from the active Phase 2 selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PruneReason {
    /// `last_usage` (or `generated_at` when never used) is older than `max_unused_days`.
    InactiveOverLimit,
    /// Eligible by recency, but ranked below `max_selected`.
    ExceededCapacity,
}

/// A stage-1 record dropped from the active Phase 2 working set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrunedRecord {
    pub record: Stage1Record,
    pub reason: PruneReason,
}

/// Partitioned Phase 2 selection output.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectionResult {
    /// Active records ranked by usage heat then recency.
    pub selected: Vec<Stage1Record>,
    /// Records dropped due to staleness or capacity cap.
    pub pruned: Vec<PrunedRecord>,
}

impl SelectionResult {
    /// Returns the thread IDs of records pruned specifically for exceeding `max_unused_days`.
    pub fn inactive_pruned_thread_ids(&self) -> Vec<String> {
        self.pruned
            .iter()
            .filter(|p| p.reason == PruneReason::InactiveOverLimit)
            .map(|p| p.record.thread_id.clone())
            .collect()
    }
}

/// Selects and ranks Stage 1 records for Phase 2 consolidation.
pub fn select_phase2_memories(
    records: &[Stage1Record],
    now: DateTime<Utc>,
    policy: SelectionPolicy,
) -> SelectionResult {
    let cutoff = now - Duration::days(i64::from(policy.max_unused_days));
    let mut eligible = Vec::new();
    let mut pruned = Vec::new();

    for record in records {
        let effective_activity = effective_activity_at(record);
        if !record.pinned && effective_activity < cutoff {
            pruned.push(PrunedRecord {
                record: record.clone(),
                reason: PruneReason::InactiveOverLimit,
            });
        } else {
            eligible.push(record.clone());
        }
    }

    eligible.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then_with(|| b.usage_count.cmp(&a.usage_count))
            .then_with(|| effective_activity_at(b).cmp(&effective_activity_at(a)))
            .then_with(|| b.source_updated_at.cmp(&a.source_updated_at))
            .then_with(|| a.thread_id.cmp(&b.thread_id))
    });

    let selected = if eligible.len() > policy.max_selected {
        let overflow = eligible.split_off(policy.max_selected);
        for record in overflow {
            pruned.push(PrunedRecord {
                record,
                reason: PruneReason::ExceededCapacity,
            });
        }
        eligible
    } else {
        eligible
    };

    SelectionResult { selected, pruned }
}

fn effective_activity_at(record: &Stage1Record) -> DateTime<Utc> {
    record.last_usage.unwrap_or(record.generated_at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use std::path::PathBuf;

    fn make_record(
        id: &str,
        generated_days_ago: i64,
        usage_count: u64,
        last_usage_days_ago: Option<i64>,
        now: DateTime<Utc>,
    ) -> Stage1Record {
        let generated_at = now - Duration::days(generated_days_ago);
        Stage1Record {
            thread_id: id.to_string(),
            source_updated_at: generated_at,
            generated_at,
            raw_memory: format!("raw {id}"),
            rollout_summary: format!("summary {id}"),
            rollout_slug: Some(id.to_string()),
            rollout_path: PathBuf::from(format!("/tmp/{id}.jsonl")),
            cwd: PathBuf::from("/workspace"),
            git_branch: None,
            usage_count,
            last_usage: last_usage_days_ago.map(|d| now - Duration::days(d)),
            pinned: false,
        }
    }

    #[test]
    fn pinned_records_exempt_from_staleness_and_capacity_pruning() {
        let now = Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 0).unwrap();
        let mut pinned_old = make_record("pinned-old", 90, 0, None, now);
        pinned_old.pinned = true;
        let records = vec![
            pinned_old,
            make_record("unpinned-hot", 2, 10, Some(1), now),
            make_record("unpinned-stale", 90, 0, None, now),
        ];

        let policy = SelectionPolicy {
            max_selected: 1,
            max_unused_days: DEFAULT_MAX_UNUSED_DAYS,
        };
        let res = select_phase2_memories(&records, now, policy);
        assert_eq!(res.selected.len(), 1);
        assert_eq!(res.selected[0].thread_id, "pinned-old");
        assert!(
            res.pruned
                .iter()
                .any(|p| p.record.thread_id == "unpinned-stale" && p.reason == PruneReason::InactiveOverLimit)
        );
        assert!(
            res.pruned
                .iter()
                .any(|p| p.record.thread_id == "unpinned-hot" && p.reason == PruneReason::ExceededCapacity)
        );
    }

    #[test]
    fn global_policy_retains_entries_up_to_180_days() {
        let now = Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 0).unwrap();
        let records = vec![
            make_record("mid-age", 100, 0, None, now),
            make_record("too-old", 200, 0, None, now),
        ];
        let policy = SelectionPolicy {
            max_selected: DEFAULT_MAX_SELECTED,
            max_unused_days: DEFAULT_GLOBAL_MAX_UNUSED_DAYS,
        };
        let res = select_phase2_memories(&records, now, policy);
        assert_eq!(res.selected.len(), 1);
        assert_eq!(res.selected[0].thread_id, "mid-age");
        assert_eq!(res.inactive_pruned_thread_ids(), vec!["too-old"]);
    }

    #[test]
    fn filters_stale_entries_and_preserves_fresh_never_used() {
        let now = Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 0).unwrap();
        let records = vec![
            // Never used, generated 5 days ago -> MUST stay (fallback to generated_at).
            make_record("fresh-never-used", 5, 0, None, now),
            // Never used, generated 35 days ago -> MUST prune (InactiveOverLimit).
            make_record("old-never-used", 35, 0, None, now),
            // Generated 60 days ago, but used 2 days ago -> MUST stay (hot!).
            make_record("old-but-hot", 60, 7, Some(2), now),
            // Generated 40 days ago, last used 31 days ago -> MUST prune.
            make_record("used-too-long-ago", 40, 10, Some(31), now),
            // Exact boundary: 30 days ago -> MUST stay (> 30 is pruned).
            make_record("boundary-30d", 30, 1, Some(30), now),
        ];

        let res = select_phase2_memories(&records, now, SelectionPolicy::default());
        let selected_ids: Vec<&str> = res.selected.iter().map(|r| r.thread_id.as_str()).collect();
        assert_eq!(
            selected_ids,
            vec!["old-but-hot", "boundary-30d", "fresh-never-used"]
        );

        let mut pruned_ids: Vec<&str> = res
            .pruned
            .iter()
            .map(|p| p.record.thread_id.as_str())
            .collect();
        pruned_ids.sort_unstable();
        assert_eq!(pruned_ids, vec!["old-never-used", "used-too-long-ago"]);
        assert!(
            res.pruned
                .iter()
                .all(|p| p.reason == PruneReason::InactiveOverLimit)
        );
    }

    #[test]
    fn ranks_by_usage_desc_then_activity_desc_and_applies_capacity_limit() {
        let now = Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 0).unwrap();
        let records = vec![
            make_record("b-count2-older", 10, 2, Some(8), now),
            make_record("a-count2-newer", 10, 2, Some(1), now),
            make_record("c-count5", 20, 5, Some(15), now),
            make_record("d-count0-newest", 1, 0, None, now),
        ];

        let policy = SelectionPolicy {
            max_selected: 3,
            max_unused_days: 30,
        };
        let res = select_phase2_memories(&records, now, policy);
        let selected_ids: Vec<&str> = res.selected.iter().map(|r| r.thread_id.as_str()).collect();
        assert_eq!(selected_ids, vec!["c-count5", "a-count2-newer", "b-count2-older"]);
        assert_eq!(res.pruned.len(), 1);
        assert_eq!(res.pruned[0].record.thread_id, "d-count0-newest");
        assert_eq!(res.pruned[0].reason, PruneReason::ExceededCapacity);
    }
}
