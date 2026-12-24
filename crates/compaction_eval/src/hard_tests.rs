use std::collections::HashSet;

use local_inference::convert::{Turn, turns_from_request};

use super::*;
use crate::case::request_with_history;
use crate::tokens::Counter;

#[test]
fn every_answer_is_planted_once_and_not_given_away() {
    for case in cases() {
        let turns = turns_from_request(&request_with_history(case.messages.clone()));
        let text = turns
            .iter()
            .flat_map(|turn| match turn {
                Turn::User(text) | Turn::Assistant { text, .. } => vec![text.as_str()],
                Turn::ToolResults(results) => results
                    .iter()
                    .map(|result| result.content.as_str())
                    .collect(),
            })
            .collect::<Vec<_>>()
            .join("\n");
        let ids = case.probes.iter().map(|probe| &probe.id);
        assert_eq!(ids.collect::<HashSet<_>>().len(), case.probes.len());
        for probe in &case.probes {
            let answer = &probe.expect[0][0];
            assert!(text.contains(answer), "{} is not planted", probe.id);
            assert!(!probe.question.contains(answer), "{}", probe.id);
        }
    }
}

#[test]
fn the_cases_are_long() {
    let mut counter = Counter::new().unwrap();
    for case in cases() {
        let turns = turns_from_request(&request_with_history(case.messages.clone()));
        let tokens = counter.turns(&turns, false);
        println!("{} {tokens} tokens, {} probes", case.id, case.probes.len());
        assert!((170_000..220_000).contains(&tokens), "{tokens}");
    }
}
