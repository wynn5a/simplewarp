//! Shows, stores and compares simulation reports.
//!
//! Only numbers and case ids appear here, so a report on local conversations gives nothing of
//! their content away.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use anyhow::Context as _;
use local_inference::convert::turns_from_request;
use serde_json::Value;

use crate::case::{Case, Origin, request_with_history};
use crate::simulate::{CompactionMetrics, Report, estimate_turns, overhead, ratio};
use crate::tokens::Counter;

impl Report {
    /// The report without local conversations, which is the part that may be committed.
    pub fn synthetic_only(&self) -> Self {
        let cases = self
            .cases
            .iter()
            .filter(|(_, windows)| {
                windows
                    .values()
                    .all(|metrics| metrics.origin == Origin::Synthetic)
            })
            .map(|(id, windows)| (id.clone(), windows.clone()))
            .collect();
        Self { cases }
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        let mut json = serde_json::to_string_pretty(self)?;
        json.push('\n');
        std::fs::write(path, json).with_context(|| format!("write {}", path.display()))
    }

    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let json =
            std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        serde_json::from_str(&json).with_context(|| format!("parse {}", path.display()))
    }
}

/// One line per case and window. Columns about compactions are averages over those that worked.
pub fn table(report: &Report) -> String {
    let mut out = format!(
        "{:<26} {:>5} {:>4} {:>7} {:>7} {:>5} {:>5} {:>4} {:>4} {:>4} {:>4} {:>5} {:>6} {:>5} {:>5} {:>4} {:>8}\n",
        "case",
        "win",
        "req",
        "peak",
        "final",
        "est",
        "cut",
        "cmp",
        "fail",
        "over",
        "dead",
        "stuck",
        "freed",
        "tail%",
        "user%",
        "bad",
        "cost"
    );
    for (id, windows) in &report.cases {
        for (window, metrics) in windows {
            let worked = metrics
                .compactions
                .iter()
                .filter(|compaction| !compaction.failed)
                .collect::<Vec<_>>();
            let average = |value: fn(&CompactionMetrics) -> f64| {
                if worked.is_empty() {
                    return "-".to_string();
                }
                let sum = worked
                    .iter()
                    .map(|compaction| value(compaction))
                    .sum::<f64>();
                format!("{:.0}", sum / worked.len() as f64)
            };
            let _ = writeln!(
                out,
                "{:<26} {:>4}k {:>4} {:>7} {:>7} {:>5.2} {:>5.2} {:>4} {:>4} {:>4} {:>4} {:>5} {:>6} {:>5} {:>5} {:>4} {:>8.0}",
                id,
                window / 1_000,
                metrics.requests,
                metrics.peak_context,
                metrics.final_context,
                metrics.estimator_ratio,
                metrics.cut_estimator_ratio,
                metrics.compactions.len(),
                metrics.compactions.len() - worked.len(),
                metrics.overflows,
                metrics.dead_ends,
                worked
                    .iter()
                    .filter(|compaction| compaction.still_over_threshold)
                    .count(),
                average(|compaction| compaction.before as f64 - compaction.after as f64),
                average(|compaction| {
                    100.0 * compaction.kept_tail as f64 / compaction.kept_target.max(1) as f64
                }),
                average(|compaction| 100.0 * compaction.user_messages_verbatim),
                metrics.violations.total(),
                metrics.input_cost,
            );
        }
    }
    out
}

/// A metric that differs between two reports. `None` where a report does not have it.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    /// `case.window.metric`, with list entries by index.
    pub metric: String,
    pub baseline: Option<Value>,
    pub current: Option<Value>,
}

pub fn compare(baseline: &Report, current: &Report) -> anyhow::Result<Vec<Change>> {
    let mut before = BTreeMap::new();
    let mut after = BTreeMap::new();
    flatten("", &serde_json::to_value(&baseline.cases)?, &mut before);
    flatten("", &serde_json::to_value(&current.cases)?, &mut after);
    let metrics = before.keys().chain(after.keys()).collect::<BTreeSet<_>>();
    Ok(metrics
        .into_iter()
        .filter(|metric| before.get(*metric) != after.get(*metric))
        .map(|metric| Change {
            metric: metric.clone(),
            baseline: before.get(metric).cloned(),
            current: after.get(metric).cloned(),
        })
        .collect())
}

fn flatten(prefix: &str, value: &Value, out: &mut BTreeMap<String, Value>) {
    let join = |key: &str| {
        if prefix.is_empty() {
            key.to_string()
        } else {
            format!("{prefix}.{key}")
        }
    };
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                flatten(&join(key), value, out);
            }
        }
        Value::Array(items) => {
            for (index, value) in items.iter().enumerate() {
                flatten(&join(&index.to_string()), value, out);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {
            out.insert(prefix.to_string(), value.clone());
        }
    }
}

/// How a conversation's stored text compares with the context its provider reported.
#[derive(Debug, Clone, PartialEq)]
pub struct Calibration {
    pub id: String,
    pub reported: u64,
    /// Reference tokens of the fixed system prompt and tools, and of the turns.
    pub overhead: u64,
    pub turns: u64,
    pub reasoning: u64,
    /// The production estimate of the turns, without reasoning.
    pub estimate: u64,
}

impl Calibration {
    /// What the report counts beyond the stored text: rules, skills, environment, MCP tools, and
    /// the difference between tokenizers. `with_reasoning` is for a provider that is sent
    /// reasoning back.
    pub fn unexplained(&self, with_reasoning: bool) -> i64 {
        let reasoning = if with_reasoning { self.reasoning } else { 0 };
        self.reported as i64 - (self.overhead + self.turns + reasoning) as i64
    }
}

/// Calibrates every local conversation that has a provider's report.
pub fn calibration(cases: &[Case], counter: &mut Counter) -> Vec<Calibration> {
    let overhead = overhead(counter);
    cases
        .iter()
        .filter(|case| case.origin == Origin::Local)
        .filter_map(|case| {
            let turns = turns_from_request(&request_with_history(case.messages.clone()));
            let sent = counter.turns(&turns, false);
            Some(Calibration {
                id: case.id.clone(),
                reported: case.reported_context?,
                overhead,
                turns: sent,
                reasoning: counter.turns(&turns, true) - sent,
                estimate: estimate_turns(&turns, false),
            })
        })
        .collect()
}

pub fn calibration_table(rows: &[Calibration]) -> String {
    let mut out = format!(
        "{:<10} {:>8} {:>8} {:>8} {:>9} {:>6} {:>12} {:>12}\n",
        "case", "reported", "overhead", "turns", "reasoning", "est", "unexplained", "w/ reasoning"
    );
    for row in rows {
        let _ = writeln!(
            out,
            "{:<10} {:>8} {:>8} {:>8} {:>9} {:>6.2} {:>12} {:>12}",
            row.id,
            row.reported,
            row.overhead,
            row.turns,
            row.reasoning,
            ratio(row.estimate, row.turns),
            row.unexplained(false),
            row.unexplained(true),
        );
    }
    out
}

#[cfg(test)]
#[path = "report_tests.rs"]
mod tests;
