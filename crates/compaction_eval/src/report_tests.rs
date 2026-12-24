use serde_json::json;
use warp_multi_agent_api as api;
use warp_multi_agent_api::message::{Message, UserQuery};

use super::*;
use crate::simulate::run;

const SECRET: &str = "the private question";

fn case(id: &str, origin: Origin) -> Case {
    Case {
        id: id.to_string(),
        origin,
        messages: vec![api::Message {
            id: "m1".to_string(),
            message: Some(Message::UserQuery(UserQuery {
                query: SECRET.to_string(),
                ..Default::default()
            })),
            ..Default::default()
        }],
        reported_context: Some(9_000),
        probes: Vec::new(),
    }
}

fn report() -> Report {
    run(
        &[
            case("local-1", Origin::Local),
            case("made", Origin::Synthetic),
        ],
        &[32_000],
    )
    .unwrap()
}

#[test]
fn a_report_shows_no_conversation_text() {
    let report = report();
    assert!(!table(&report).contains(SECRET));
    assert!(!serde_json::to_string(&report).unwrap().contains(SECRET));
}

#[test]
fn only_synthetic_cases_are_left_for_committing() {
    let cases = report().synthetic_only().cases;
    assert_eq!(cases.keys().collect::<Vec<_>>(), ["made"]);
}

#[test]
fn a_report_survives_json() {
    let report = report();
    let json = serde_json::to_string(&report).unwrap();
    assert_eq!(serde_json::from_str::<Report>(&json).unwrap(), report);
}

#[test]
fn compare_lists_only_what_changed() {
    let baseline = report();
    assert_eq!(compare(&baseline, &baseline).unwrap(), []);

    let mut current = baseline.clone();
    let metrics = current
        .cases
        .get_mut("made")
        .and_then(|windows| windows.get_mut(&32_000))
        .unwrap();
    metrics.requests = 7;
    assert_eq!(
        compare(&baseline, &current).unwrap(),
        [Change {
            metric: "made.32000.requests".to_string(),
            baseline: Some(json!(1)),
            current: Some(json!(7)),
        }]
    );
}

#[test]
fn calibration_covers_local_cases_and_accounts_for_the_whole_report() {
    let mut counter = Counter::new().unwrap();
    let cases = [
        case("local-1", Origin::Local),
        case("made", Origin::Synthetic),
    ];
    let rows = calibration(&cases, &mut counter);

    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(
        row.unexplained(false),
        9_000 - (row.overhead + row.turns) as i64
    );
}
