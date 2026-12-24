//! Translates the SSH host denylist's regexes into the POSIX extended syntax that the bundled shell
//! scripts can match with, because the `ssh` wrapper decides inside the shell.

use itertools::Itertools;
use regex_syntax::hir::{Class, Hir, HirKind, Look};

/// The largest repetition count POSIX guarantees (`RE_DUP_MAX`).
const MAX_REPETITION: u32 = 255;

/// Returns `pattern` as a POSIX extended regex that is also valid PCRE, which fish uses. Returns
/// `None` if it is invalid, matches every host by being empty, or uses something POSIX cannot
/// express, such as a word boundary.
pub fn to_posix_pattern(pattern: &str) -> Option<String> {
    let hir = regex_syntax::parse(pattern).ok()?;
    translate(&hir).filter(|translated| !translated.is_empty())
}

fn translate(hir: &Hir) -> Option<String> {
    match hir.kind() {
        HirKind::Empty => Some(String::new()),
        HirKind::Literal(literal) => {
            let text = std::str::from_utf8(&literal.0).ok()?;
            if text.chars().any(char::is_control) {
                return None;
            }
            Some(text.chars().map(escape).collect())
        }
        HirKind::Class(class) => translate_class(class),
        HirKind::Look(look) => match look {
            Look::Start | Look::StartLF | Look::StartCRLF => Some("^".to_owned()),
            Look::End | Look::EndLF | Look::EndCRLF => Some("$".to_owned()),
            Look::WordAscii
            | Look::WordAsciiNegate
            | Look::WordUnicode
            | Look::WordUnicodeNegate
            | Look::WordStartAscii
            | Look::WordEndAscii
            | Look::WordStartUnicode
            | Look::WordEndUnicode
            | Look::WordStartHalfAscii
            | Look::WordEndHalfAscii
            | Look::WordStartHalfUnicode
            | Look::WordEndHalfUnicode => None,
        },
        HirKind::Repetition(repetition) => {
            let sub = translate(&repetition.sub)?;
            if sub.is_empty() {
                return Some(sub);
            }
            if repetition.min.max(repetition.max.unwrap_or(0)) > MAX_REPETITION {
                return None;
            }
            let suffix = match (repetition.min, repetition.max) {
                (0, None) => "*".to_owned(),
                (1, None) => "+".to_owned(),
                (0, Some(1)) => "?".to_owned(),
                (min, None) => format!("{{{min},}}"),
                (min, Some(max)) => format!("{{{min},{max}}}"),
            };
            Some(format!("({sub}){suffix}"))
        }
        HirKind::Capture(capture) => translate(&capture.sub),
        HirKind::Concat(parts) => parts.iter().map(translate).collect(),
        HirKind::Alternation(branches) => {
            let branches: Vec<_> = branches.iter().map(translate).collect::<Option<_>>()?;
            let alternatives = branches
                .iter()
                .filter(|branch| !branch.is_empty())
                .join("|");
            // POSIX leaves an empty alternative undefined.
            let optional = if branches.iter().any(String::is_empty) {
                "?"
            } else {
                ""
            };
            Some(format!("({alternatives}){optional}"))
        }
    }
}

/// Lists the class's printable ASCII characters one by one, since the order of a bracket range
/// depends on the shell's locale.
fn translate_class(class: &Class) -> Option<String> {
    let is_member = |c: char| match class {
        Class::Unicode(class) => class
            .iter()
            .any(|range| (range.start()..=range.end()).contains(&c)),
        Class::Bytes(class) => class
            .iter()
            .any(|range| (range.start()..=range.end()).contains(&(c as u8))),
    };
    let printable = ' '..='~';
    if printable.clone().all(is_member) {
        return Some(".".to_owned());
    }

    // POSIX and PCRE read these differently inside brackets.
    let (special, plain): (Vec<char>, Vec<char>) = printable
        .filter(|c| is_member(*c))
        .partition(|c| matches!(c, '[' | ']' | '^' | '-' | '\\'));
    let mut alternatives: Vec<String> = special.into_iter().map(escape).collect();
    if !plain.is_empty() {
        alternatives.push(format!("[{}]", plain.iter().collect::<String>()));
    }
    (!alternatives.is_empty()).then(|| format!("({})", alternatives.join("|")))
}

fn escape(c: char) -> String {
    match c {
        '\\' | '.' | '[' | '(' | ')' | '*' | '+' | '?' | '{' | '|' | '^' | '$' => format!("\\{c}"),
        c => c.to_string(),
    }
}

#[cfg(test)]
#[path = "ssh_host_pattern_tests.rs"]
mod tests;
