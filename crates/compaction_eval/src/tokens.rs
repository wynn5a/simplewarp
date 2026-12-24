//! Reference token counts, from a real tokenizer.
//!
//! The estimator under test cannot also be the yardstick. `o200k_base` is exact for current OpenAI
//! models and an approximation for the rest.

use std::collections::HashMap;

use local_inference::convert::Turn;
use tiktoken_rs::{CoreBPE, o200k_base};

pub struct Counter {
    bpe: CoreBPE,
    seen: HashMap<String, u64>,
}

impl Counter {
    pub fn new() -> anyhow::Result<Self> {
        Ok(Self {
            bpe: o200k_base()?,
            seen: HashMap::new(),
        })
    }

    pub fn text(&mut self, text: &str) -> u64 {
        if let Some(tokens) = self.seen.get(text) {
            return *tokens;
        }
        let tokens = self.bpe.encode_ordinary(text).len() as u64;
        self.seen.insert(text.to_string(), tokens);
        tokens
    }

    /// The tokens of a turn as a provider is sent it. Reasoning counts only for a provider that is
    /// sent it back.
    pub fn turn(&mut self, turn: &Turn, replays_reasoning: bool) -> u64 {
        match turn {
            Turn::User(text) => self.text(text),
            Turn::Assistant {
                text,
                reasoning,
                tool_calls,
            } => {
                let reasoning = if replays_reasoning {
                    self.text(reasoning)
                } else {
                    0
                };
                let calls = tool_calls
                    .iter()
                    .map(|call| self.text(&call.name) + self.text(&call.arguments.to_string()))
                    .sum::<u64>();
                self.text(text) + reasoning + calls
            }
            Turn::ToolResults(results) => results
                .iter()
                .map(|result| self.text(&result.content))
                .sum(),
        }
    }

    pub fn turns(&mut self, turns: &[Turn], replays_reasoning: bool) -> u64 {
        turns
            .iter()
            .map(|turn| self.turn(turn, replays_reasoning))
            .sum()
    }
}
