use super::to_posix_pattern;

#[test]
fn translates_what_posix_can_express() {
    for (pattern, expected) in [
        ("prod", "prod"),
        (r"^db\d+\.internal$", r"^db(([0123456789]))+\.internal$"),
        ("prod|staging", "(prod|staging)"),
        ("^web(-old)?$", "^web(-old)?$"),
        ("x(|ab|cd)", "x(ab|cd)?"),
        ("[a-c.-]", "(-|[.abc])"),
        ("a{2,3}", "(a){2,3}"),
        (".*", "(.)*"),
    ] {
        assert_eq!(
            to_posix_pattern(pattern).as_deref(),
            Some(expected),
            "{pattern}"
        );
    }
}

#[test]
fn rejects_what_shells_cannot_match() {
    for pattern in ["", "(", r"\bprod\b", "a{256}", r"\x00", "[^ -~]"] {
        assert_eq!(to_posix_pattern(pattern), None, "{pattern}");
    }
}

/// Runs the bundled scripts' own functions, so the pattern syntax and the shells stay in step.
#[cfg(unix)]
#[test]
fn bundled_shell_functions_agree_with_the_regex() {
    use command::blocking::Command;

    let patterns = [
        "^prod$",
        r"^db\d+\.internal$",
        r"(?i)^WEB-[^.]+\.eu$",
        "deploy@",
        r"^10\.0\.(1|2)\.",
        r"[\[\]^-]x",
    ];
    let hosts = [
        ("prod", "prod"),
        ("root@prod", "prod"),
        ("ssh://root@prod:22", "prod"),
        ("prod2", "prod2"),
        ("db12.internal", "db12.internal"),
        ("db12xinternal", "db12xinternal"),
        ("web-a.eu", "web-a.eu"),
        ("web-a.b.eu", "web-a.b.eu"),
        ("deploy@staging", "staging"),
        ("10.0.2.7", "10.0.2.7"),
        ("10.0.3.7", "10.0.3.7"),
        ("a-x", "a-x"),
    ];

    let mut tested = 0;
    for (shell, script, end) in [
        (
            "bash",
            include_str!("../../../assets/bundled/bootstrap/bash_body.sh"),
            "}",
        ),
        (
            "zsh",
            include_str!("../../../assets/bundled/bootstrap/zsh_body.sh"),
            "}",
        ),
        (
            "fish",
            include_str!("../../../assets/bundled/bootstrap/fish.sh"),
            "end",
        ),
    ] {
        if Command::new(shell).arg("--version").output().is_err() {
            continue;
        }
        tested += 1;
        let functions = shell_function(script, "is_interactive_ssh_session", end)
            + &shell_function(script, "warp_is_ssh_host_denylisted", end);
        let (skip_config, argument_separator, arguments) = match shell {
            "bash" => ("--norc", "bash", "\"$@\""),
            "zsh" => ("--no-rcs", "zsh", "\"$@\""),
            _ => ("--no-config", "--", "$argv"),
        };
        let program = format!(
            "{functions}\nis_interactive_ssh_session {arguments} && warp_is_ssh_host_denylisted"
        );
        for pattern in patterns {
            let regex = regex::Regex::new(pattern).unwrap();
            for (destination, host) in hosts {
                let status = Command::new(shell)
                    .env(
                        "WARP_SSH_HOSTS_DENYLIST",
                        to_posix_pattern(pattern).unwrap(),
                    )
                    .args([skip_config, "-c", &program, argument_separator])
                    .args(["-p", "22", destination])
                    .status()
                    .unwrap();
                assert_eq!(
                    status.success(),
                    regex.is_match(destination) || regex.is_match(host),
                    "{shell}: {pattern} against {destination}"
                );
            }
        }
    }
    assert!(tested > 0, "no shell to test with");
}

#[cfg(unix)]
fn shell_function(script: &str, name: &str, end: &str) -> String {
    let mut lines = script
        .lines()
        .skip_while(|line| !line.trim_start().starts_with(&format!("function {name}")));
    let first = lines.next().expect("the function exists");
    let indent = &first[..first.len() - first.trim_start().len()];
    let last = format!("{indent}{end}");
    let mut body = format!("{first}\n");
    for line in lines {
        body += &format!("{line}\n");
        if line == last {
            break;
        }
    }
    body
}
