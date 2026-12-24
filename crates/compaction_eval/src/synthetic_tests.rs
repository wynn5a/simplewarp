use std::collections::{HashMap, HashSet};

use local_inference::convert::{Turn, turns_from_request};

use super::*;
use crate::case::request_with_history;
use crate::tokens::Counter;

fn turns_of(case: &Case) -> Vec<Turn> {
    turns_from_request(&request_with_history(case.messages.clone()))
}

/// What every provider is sent, so without reasoning.
fn rendered(case: &Case) -> String {
    turns_of(case)
        .into_iter()
        .flat_map(|turn| match turn {
            Turn::User(text) => vec![text],
            Turn::Assistant {
                text, tool_calls, ..
            } => std::iter::once(text)
                .chain(tool_calls.iter().map(|call| call.arguments.to_string()))
                .collect(),
            Turn::ToolResults(results) => {
                results.into_iter().map(|result| result.content).collect()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase()
}

#[test]
fn ids_are_unique() {
    let mut seen = HashSet::new();
    for case in cases() {
        assert!(seen.insert(case.id.clone()));
        for message in &case.messages {
            assert!(seen.insert(message.id.clone()), "{}", message.id);
        }
        for probe in &case.probes {
            assert!(seen.insert(probe.id.clone()), "{}", probe.id);
        }
    }
}

#[test]
fn every_call_has_one_result_and_every_result_a_call() {
    for case in cases() {
        let mut calls = HashMap::new();
        for message in &case.messages {
            match message.message.as_ref() {
                Some(Message::ToolCall(call)) => {
                    assert!(calls.insert(call.tool_call_id.clone(), 0).is_none());
                }
                Some(Message::ToolCallResult(result)) => {
                    *calls.get_mut(&result.tool_call_id).expect("call first") += 1;
                }
                _ => {}
            }
        }
        assert!(calls.values().all(|results| *results == 1), "{}", case.id);
    }
}

#[test]
fn generation_is_deterministic() {
    for (first, second) in cases().into_iter().zip(cases()) {
        assert_eq!(first.messages, second.messages);
        assert_eq!(first.probes, second.probes);
    }
}

#[test]
fn probe_answers_are_in_the_conversation_but_not_in_the_question() {
    for case in cases() {
        assert!((8..=14).contains(&case.probes.len()), "{}", case.id);
        let text = rendered(&case);
        for probe in &case.probes {
            let question = probe.question.to_lowercase();
            for group in &probe.expect {
                let occurs =
                    |text: &str| group.iter().any(|item| text.contains(&item.to_lowercase()));
                assert!(occurs(&text), "{}: {group:?} is not planted", probe.id);
                assert!(!occurs(&question), "{}: {group:?} is given away", probe.id);
            }
        }
    }
}

#[test]
fn sizes_are_in_their_bands() {
    let bands = HashMap::from([
        ("coding-long-en", 130_000..170_000),
        ("coding-long-zh", 85_000..115_000),
        ("huge-diffs", 68_000..92_000),
        ("noisy-output", 100_000..135_000),
        ("long-single-turn", 50_000..70_000),
        ("corrections", 50_000..70_000),
        ("skill-session", 42_000..58_000),
    ]);
    let mut counter = Counter::new().expect("tokenizer");
    let outside = cases()
        .iter()
        .filter_map(|case| {
            let tokens = counter.turns(&turns_of(case), false);
            println!("{} {tokens} tokens, {} probes", case.id, case.probes.len());
            (!bands[case.id.as_str()].contains(&tokens)).then(|| (case.id.clone(), tokens))
        })
        .collect::<Vec<_>>();
    assert!(outside.is_empty(), "{outside:?}");
}
