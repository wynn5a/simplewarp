//! Conversations dense with small facts, to tell apart algorithms that both pass the
//! [`synthetic`](crate::synthetic) cases.
//!
//! Each case is a long run of unrelated chores. The id of a probe names where its answer is, so
//! that a result shows what kind of place loses facts, the ones that favour neither algorithm
//! included.

use crate::case::{Case, ProbeKind};
use crate::synthetic::{Language, Session, build_log};

const TOPICS: [&str; 24] = [
    "invoice exporter",
    "avatar resizer",
    "session reaper",
    "webhook dispatcher",
    "search indexer",
    "audit trail writer",
    "currency converter",
    "email digest builder",
    "feature toggle cache",
    "geo lookup service",
    "coupon validator",
    "thumbnail sprite packer",
    "password reset flow",
    "stock level poller",
    "tax rule loader",
    "chat transcript archiver",
    "map tile prefetcher",
    "subtitle aligner",
    "crash report uploader",
    "holiday calendar sync",
    "referral tracker",
    "print queue monitor",
    "sensor data smoother",
    "loyalty point ledger",
];
const PEOPLE: [&str; 24] = [
    "Ottoline",
    "Bram",
    "Xiomara",
    "Fergus",
    "Ludmila",
    "Casimir",
    "Yevgenia",
    "Thaddeus",
    "Ines",
    "Percival",
    "Saoirse",
    "Anselm",
    "Beatrix",
    "Kofi",
    "Rosalind",
    "Dmitri",
    "Henrike",
    "Mateus",
    "Philippa",
    "Ignatius",
    "Wilhelmina",
    "Tobiah",
    "Zuleika",
    "Evander",
];
const LABELS: [&str; 24] = [
    "heron", "quartz", "bramble", "cobalt", "juniper", "saffron", "walrus", "gimlet", "marigold",
    "tundra", "pewter", "lantern", "bobbin", "cinder", "osprey", "thimble", "velvet", "anchor",
    "mulberry", "falcon", "garnet", "nettle", "parsnip", "zephyr",
];

/// The chores asked about. The later ones can be in the tail that is kept word for word.
const PROBED: usize = 18;

/// Where in a log its one fact is, in characters. The old limit showed the first 2,000.
const HEAD_AT: usize = 1_450;
const MIDDLE_AT: usize = 4_500;
const LOG_LINES: usize = 150;

pub fn cases() -> Vec<Case> {
    vec![chores("chores-a", 5), chores("chores-b", 11)]
}

fn chores(id: &'static str, shift: usize) -> Case {
    use ProbeKind::*;
    let mut s = Session::new(id, Language::English);
    for step in 0..TOPICS.len() {
        let topic = TOPICS[(step + shift) % TOPICS.len()];
        let person = PEOPLE[(step * 5 + shift) % PEOPLE.len()];
        let label = LABELS[(step * 7 + shift) % LABELS.len()];
        let limit = 137 + s.seq.below(9_000);
        let port = 20_000 + s.seq.below(9_000);
        let asides = [
            (
                format!("{person} signs this one off, so put that name in the commit message."),
                format!("Who signs off the {topic}?"),
                person.to_string(),
            ),
            (
                format!("It must never hold more than {limit} records in memory."),
                format!("How many records may the {topic} hold in memory at most?"),
                limit.to_string(),
            ),
            (
                format!("Tag its metrics `{label}`, the dashboards look for that."),
                format!("Which tag do the metrics of the {topic} need?"),
                label.to_string(),
            ),
            (
                format!("On staging it listens on {port}, not on the default port."),
                format!("Which port does the {topic} listen on in staging?"),
                port.to_string(),
            ),
        ];
        let opening = [
            "Next one, whenever you are ready: the",
            "That looks fine, moving on. Please take care of the",
            "OK. Now something different, I need you to look at the",
            "Thanks. Before I forget, there is also the",
        ][step % 4];
        let padding = [
            "It has been flaky for weeks and support keeps forwarding me screenshots of it. Keep the change small, I have a branch open on the files next to it and the last merge was painful.",
            "I don't need a design document, just make it work and tell me when the tests are green. If something looks wrong in the neighbouring code, mention it but leave it alone.",
            "Nobody has touched this since it was written, so read it before you trust the comments. I would rather it stopped loudly than carried on with half the data.",
            "This one came up in the retro again. It is not urgent, but I want it out of the way before the release branch is cut, and I don't want to hear about it a fourth time.",
        ][s.seq.below(4)];
        s.user(&format!(
            "{opening} {topic}. {} {padding} {} {}",
            asides[step % 4].0,
            asides[(step + 1) % 4].0,
            asides[(step + 2) % 4].0,
        ));
        s.work(1, 9);

        let value = 1_000 + s.seq.below(8_999);
        let slug = topic.replace(' ', "_");
        let failure = format!(
            "---- {slug}::keeps_every_record stdout ----\nassertion failed: expected {value} records after the {topic} ran\n"
        );
        let mut log = build_log(&mut s.seq, LOG_LINES, Language::English);
        let place = match step % 4 {
            0 | 2 => "tail",
            1 => "head",
            _ => "middle",
        };
        let at = match place {
            "tail" => log.len(),
            "head" => line_start(&log, HEAD_AT),
            _ => line_start(&log, MIDDLE_AT),
        };
        log.insert_str(at, &failure);
        s.shell(&format!("cargo test -p jobs {slug}"), 101, &log);
        s.say("One test fails. Let me look at the code behind it.");
        s.work(1, 9);

        let millis = 11 + s.seq.below(900);
        s.say(&format!(
            "The {topic} is done and its tests pass. A full run now takes {millis} ms."
        ));

        if step < PROBED {
            for offset in 0..2 {
                let (_, question, answer) = &asides[(step + offset) % 4];
                s.probe(Constraint, question, &[&[answer]], &[]);
                s.name_last_probe(&format!("user-{step}-{offset}"));
            }
            s.probe(
                Error,
                &format!("How many records did the failing {topic} test expect?"),
                &[&[&value.to_string(), &thousands(value)]],
                &[],
            );
            s.name_last_probe(&format!("{place}-{step}"));
            if step % 2 == 1 {
                s.probe(
                    State,
                    &format!("How many ms does a full run of the finished {topic} take?"),
                    &[&[&millis.to_string()]],
                    &[],
                );
                s.name_last_probe(&format!("reply-{step}"));
            }
        }
    }
    s.finish()
}

fn thousands(value: usize) -> String {
    format!("{},{:03}", value / 1_000, value % 1_000)
}

/// The start of the first line at or after `at`, in a log that is all ASCII.
fn line_start(log: &str, at: usize) -> usize {
    log[at..]
        .find('\n')
        .map_or(log.len(), |newline| at + newline + 1)
}

#[cfg(test)]
#[path = "hard_tests.rs"]
mod tests;
