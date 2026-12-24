use super::*;

struct TestAssetProvider;

impl AssetProvider for TestAssetProvider {
    fn get(&self, path: &str) -> anyhow::Result<Cow<'_, [u8]>> {
        let content = match path {
            "bundled/bootstrap/bash.sh" => "#include hello_world",
            "bundled/bootstrap/fish.sh" => "# this is a comment\nthis_is_a_command",
            "bundled/bootstrap/zsh.sh" => {
                "asdf\n#include whitespace\n    prepended whitespace\n\n\n"
            }
            "bundled/bootstrap/pwsh.ps1" => {
                r#"# This is a comment
                Write-Output 'Testing some output'
                function test1 {
                    [Diagnostics.CodeAnalysis.SuppressMessageAttribute('PSAvoidUsingInvokeExpression', '', Justification = 'We actually need it')]
                    param([string]$command)
                    Invoke-Expression $command
                }"#
            }
            "hello_world" => "hello world!",
            "whitespace" => "no whitespace\n\n\n yes whitespace!",
            _ => anyhow::bail!("path not found in assets"),
        };
        Ok(Cow::Borrowed(content.as_bytes()))
    }
}

#[test]
fn test_include_directive() {
    assert_eq!(
        decode_script(&script_for_shell(ShellType::Bash, &TestAssetProvider)),
        "hello world!\n"
    );
}

#[test]
fn test_trims_comments() {
    assert_eq!(
        decode_script(&script_for_shell(ShellType::Fish, &TestAssetProvider)),
        "this_is_a_command\n"
    );
}

#[test]
fn test_trims_whitespace() {
    assert_eq!(
        decode_script(&script_for_shell(ShellType::Zsh, &TestAssetProvider)),
        "asdf\nno whitespace\n yes whitespace!\n prepended whitespace\n"
    );
}

#[test]
fn test_trims_powershell_specifics() {
    assert_eq!(
        decode_script(&script_for_shell(ShellType::PowerShell, &TestAssetProvider)),
        " Write-Output 'Testing some output'\n function test1 {\n param([string]$command)\n Invoke-Expression $command\n }\n"
    );
}

fn decode_script(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).expect("should not fail to decode")
}

/// The definition of `name` in the zsh bootstrap script, which indents its functions by two spaces.
#[cfg(unix)]
fn zsh_function(name: &str) -> &'static str {
    const ZSH_BODY: &str = include_str!("../../assets/bundled/bootstrap/zsh_body.sh");
    let start = ZSH_BODY.find(&format!("\n  {name} () {{\n")).unwrap();
    let len = ZSH_BODY[start..].find("\n  }\n").unwrap() + "\n  }\n".len();
    &ZSH_BODY[start..start + len]
}

#[cfg(unix)]
#[test]
fn zsh_message_encoding_handles_special_characters_and_user_options() {
    use command::blocking::Command;

    if !std::path::Path::new("/bin/zsh").exists() {
        return;
    }

    let functions = [
        "warp_escape_json",
        "warp_hex_encode_string",
        "warp_escape_ps1",
    ]
    .map(zsh_function)
    .concat();
    let special = "q\"uo\\te\\n \u{8}\t\u{c}\r *?[a]~ $(x) `y` %s 'é 你好 ☁️\n\nend\n";
    let inputs = [
        String::new(),
        "-n".to_owned(),
        special.to_owned(),
        // Long enough to take the paths that start other processes.
        special.repeat(600),
    ];

    for options in [
        "",
        "setopt ksharrays",
        "setopt shwordsplit extendedglob",
        "setopt noglob",
    ] {
        for input in &inputs {
            let run = |function: &str| {
                let output = Command::new("/bin/zsh")
                    .args(["-f", "-c"])
                    .arg(format!("{functions}\n{options}\n{function} \"$1\""))
                    .args(["zsh", input])
                    .env("LC_ALL", "en_US.UTF-8")
                    .output()
                    .unwrap();
                String::from_utf8(output.stdout).unwrap()
            };

            assert_eq!(
                serde_json::from_str::<String>(&format!("\"{}\"", run("warp_escape_json")))
                    .unwrap(),
                *input,
                "{options}"
            );
            assert_eq!(
                run("warp_hex_encode_string"),
                hex::encode(input),
                "{options}"
            );
            assert_eq!(
                run("warp_escape_ps1"),
                hex::encode(format!("{input}\n").replace('\n', " ")),
                "{options}"
            );
        }
    }
}
