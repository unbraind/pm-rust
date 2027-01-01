//! Argument-vector rendering and decoding boundaries.
use super::*;
use crate::test_advice_corpus as corpus;

/// Every argument spelling survives the platform renderer and its nonexecuting decoder.
#[test]
fn round15_command_argument_round_trip() {
    for value in corpus::VALUES {
        let args = ["--pm-path", value, "comment", value, "--message", value];
        let command = render_pm_command(args);
        let expected = std::iter::once("pm")
            .chain(args)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let expected = if Dialect::current() == Dialect::Cmd {
            expected
                .into_iter()
                .map(|token| token.replace("\r\n", " ").replace(['\r', '\n'], " "))
                .collect()
        } else {
            expected
        };
        assert_eq!(parse_command_args(&command), Some(expected));
    }
    assert_eq!(
        render_pm_command(["get", "sample-ordinary"]),
        "pm get sample-ordinary"
    );
    assert_eq!(parse_command_args(" \t\n"), Some(vec![]));
    let quote = if Dialect::current() == Dialect::PowerShell {
        "'"
    } else {
        "\""
    };
    assert_eq!(parse_command_args(&format!("pm {quote}unterminated")), None);
}

/// POSIX escapes preserve literals without ever evaluating shell syntax.
#[test]
fn round15_posix_decoder_edges() {
    let parse = |text| parse_for_shell(text, false, Dialect::Posix);
    for (text, args) in [
        ("pm 'single quoted'", vec!["pm", "single quoted"]),
        ("pm \"a\\qb\"", vec!["pm", "a\\qb"]),
        ("pm a\\ b", vec!["pm", "a b"]),
        ("pm a\\\nb", vec!["pm", "ab"]),
        ("pm \"a\\\nb\"", vec!["pm", "ab"]),
        ("pm 'a\\b'", vec!["pm", "a\\b"]),
    ] {
        assert_eq!(
            parse(text),
            Some(args.into_iter().map(str::to_owned).collect())
        );
    }
    for input in [
        "pm a;b",
        "pm a&&b",
        "pm a|b",
        "pm <input",
        "pm >output",
        "pm (x)",
        "pm $(x)",
        "pm `x`",
        "pm \"$(x)\"",
    ] {
        assert_eq!(parse(input), None);
    }
    assert_eq!(parse("\\\n"), Some(vec![]));
    assert_eq!(parse("pm trailing\\"), None);
    assert_eq!(parse("pm 'unclosed"), None);
}

/// Concrete commands preserve every argument when parsed by the platform's POSIX shell.
#[cfg(unix)]
#[test]
fn round15_posix_shell_argument_round_trip() -> Result<(), Box<dyn std::error::Error>> {
    for value in corpus::VALUES {
        let args = ["--pm-path", value, "comment", value, "--message", value];
        let command = std::iter::once("pm".to_owned())
            .chain(args.map(|arg| Dialect::Posix.quote(arg)))
            .collect::<Vec<_>>()
            .join(" ");
        corpus::assert_shell_args(
            &command,
            &std::iter::once("pm").chain(args).collect::<Vec<_>>(),
        )?;
    }
    Ok(())
}

/// Windows halves backslashes before a quote: even runs toggle quoting, odd runs escape it.
#[test]
fn round19_windows_decoder_edges() {
    let parse = |text| parse_for_shell(text, false, Dialect::Cmd);
    // Two backslashes emit one literal backslash and open or close the quoted span.
    // One or three emit zero or one backslash plus a literal quote, without toggling.
    // Runs not followed by a quote (including a trailing run) stay literal.
    for (text, args) in [
        (r#"pm a\\"b c""#, vec!["pm", r"a\b c"]),
        (r#"pm "a\\"b"#, vec!["pm", r"a\b"]),
        (r#"pm a\"b"#, vec!["pm", r#"a"b"#]),
        (r#"pm a\\\"b"#, vec!["pm", r#"a\"b"#]),
        (r#"pm "a\"b""#, vec!["pm", r#"a"b"#]),
        (r#"pm "a\\\"b""#, vec!["pm", r#"a\"b"#]),
        (r"pm a\\", vec!["pm", r"a\\"]),
        (r"pm a\\b", vec!["pm", r"a\\b"]),
    ] {
        assert_eq!(
            parse(text),
            Some(args.into_iter().map(str::to_owned).collect()),
            "{text}"
        );
    }
    assert_eq!(parse(r#"pm a\\"b"#), None);
    assert_eq!(parse(r#"pm "a\\"b""#), None);
}

/// Strict Windows recovery accepts quoted operators only as argument data.
#[test]
fn windows_recovery_rejects_unquoted_command_operators() {
    for operator in ["&&", "&", "||", "|", "<", ">", "(", ")"] {
        let unquoted = format!("pm get first {operator} pm get second");
        assert!(
            parse_for_shell(&unquoted, true, Dialect::Cmd).is_none(),
            "{unquoted}"
        );
        assert!(
            parse_for_shell(&unquoted, false, Dialect::Cmd).is_some(),
            "{unquoted}"
        );
        let quoted = format!(r#"pm get "{operator}""#);
        assert_eq!(
            parse_for_shell(&quoted, true, Dialect::Cmd),
            Some(["pm", "get", operator].map(str::to_owned).to_vec())
        );
    }
}

/// All selectable dialects preserve literal token boundaries; cmd folds line breaks.
#[test]
fn shell_dialect_literal_arguments() {
    for shell in [Dialect::Cmd, Dialect::PowerShell, Dialect::Posix] {
        for value in [
            "ordinary",
            "@scope/package",
            "--",
            "=left",
            "line\r\nbreak",
            "a\tb",
            "a\x1bb",
            "a\u{85}b",
            "tail\\",
            "two words",
            "a%b",
            "a%&b",
            "x\"y",
            "We’re here!",
            "tick's",
            "",
        ] {
            let rendered = shell.quote(value);
            let expected = if shell == Dialect::Cmd {
                value.replace("\r\n", " ")
            } else {
                value.to_owned()
            };
            assert_eq!(
                parse_for_shell(&rendered, true, shell),
                Some(vec![expected]),
                "{rendered}"
            );
        }
    }
}

/// Explicit shell aliases select a parser independently of the platform default.
#[test]
fn explicit_shell_aliases_parse_their_own_literal_arguments() {
    for (name, literal) in [
        (" Bash ", "'two words'"),
        (" CMD.EXE ", "\"two words\""),
        (" PwSh ", "'two words'"),
        (" PowerShell ", "'tick''s'"),
    ] {
        let shell = Dialect::from_name(name);
        let value = if name.trim() == "PowerShell" {
            "tick's"
        } else {
            "two words"
        };
        assert_eq!(
            parse_for_shell(literal, true, shell),
            Some(vec![value.to_owned()]),
            "{name}"
        );
    }
    assert!(matches!(Dialect::from_name("unknown"), Dialect::Cmd) == cfg!(windows));
}

/// Truncated or spliced dialect-specific argument encodings have no executable argv.
#[test]
fn shell_dialect_rejects_malformed_literal_tokens() {
    for input in [
        r#"pm ^"unfinished"#,
        r#"pm ^"a^xb^""#,
        r#"pm ^"a&b^""#,
        r#"pm ^"a%^"b"#,
        r#"pm ^"a% x^""#,
        "pm ^x",
        "pm ^",
        r#"pm ^"unfinished^"#,
    ] {
        assert!(
            parse_for_shell(input, true, Dialect::Cmd).is_none(),
            "{input}"
        );
    }
    assert!(parse_for_shell("pm invalid!", true, Dialect::PowerShell).is_none());
    let windows_arg = r"a\ path\";
    assert_eq!(
        parse_for_shell(&Dialect::Cmd.quote(windows_arg), true, Dialect::Cmd),
        Some(vec![windows_arg.to_owned()])
    );
}

/// Only the generated one-element array is a literal stop marker in native argv.
#[test]
fn powershell_stop_marker_round_trip() {
    let shell = Dialect::PowerShell;
    let values = ["pm", "search", "--", "--%", "two words", "--%"];
    let command = values.map(|arg| shell.quote(arg)).join(" ");
    assert_eq!(command, "pm search '--' (,'--%') 'two words' (,'--%')");
    assert_eq!(
        parse_for_shell("pm (,'--%')\t(,'--%')\nword", false, shell),
        Some(["pm", "--%", "--%", "word"].map(str::to_owned).to_vec())
    );
    for single_command in [false, true] {
        assert_eq!(
            parse_for_shell(&command, single_command, shell),
            Some(values.map(str::to_owned).to_vec())
        );
        for unsupported in [
            "pm search -- --% 'two words'",
            "pm search '--' '--%' 'two words'",
            "pm search '--' '--%'",
            "pm search '--' ('--%') 'two words'",
            "pm search '--' (,'not a marker')",
            "pm search '--' (,'--%')suffix",
            "pm search '--' (,'--%'",
        ] {
            assert_eq!(parse_for_shell(unsupported, single_command, shell), None);
        }
    }
}

/// Only offer a shell command if it preserves every argument on that shell.
#[test]
fn replay_for_shell_withholds_only_unrepresentable_commands() {
    for shell in [Dialect::Cmd, Dialect::Posix, Dialect::PowerShell] {
        for text in [
            "line\rbreak",
            "line\nbreak",
            "line\r\nbreak",
            "a\tb",
            "a\x1bb",
            "a\u{85}b",
            "single line",
            "100%",
        ] {
            let args = ["update", "sample-close", "--resolution", text];
            let command = replay_for_shell("pm", &args, shell);
            if text.chars().any(char::is_control) {
                assert!(command.is_none());
            } else {
                assert_eq!(
                    command.and_then(|cmd| parse_for_shell(&cmd, true, shell)),
                    Some(
                        std::iter::once("pm")
                            .chain(args)
                            .map(str::to_owned)
                            .collect()
                    )
                );
            }
        }
        assert!(replay_for_shell("pm", &["a\0b"], shell).is_none());
    }
}

/// A path is named from the current directory, and as it is where no relative path exists.
#[test]
fn paths_lead_from_the_current_directory() -> Result<(), Box<dyn std::error::Error>> {
    use std::path::{Path, PathBuf};
    let root = std::env::current_dir()?;
    for (from, target, expected) in [
        ("a", "a", Some(".")),
        ("a", "a/b/c", Some("b/c")),
        ("a/b", "a", Some("..")),
        ("a/b", "c/d", Some("../../c/d")),
    ] {
        assert_eq!(
            relative_path(&root.join(from), &root.join(target)),
            expected.map(PathBuf::from)
        );
    }
    assert_eq!(relative_path(Path::new("a"), Path::new("b")), None);
    assert_eq!(
        path_from_current_directory(&root.join("locks")),
        Path::new("locks").display().to_string()
    );
    assert_eq!(path_from_current_directory(Path::new("")), "");
    // A canonical path leads from here as well, and another volume is named as Node does.
    let canonical = std::fs::canonicalize(&root)?.join("locks");
    assert_eq!(path_from_current_directory(&canonical), "locks");
    for (canonical, ordinary) in [
        (r"\\?\Q:\tracker\locks", r"Q:\tracker\locks"),
        (r"\\?\UNC\host\share\locks", r"\\host\share\locks"),
        (r"\\?\Volume{1-2}\locks", r"\\?\Volume{1-2}\locks"),
        ("/tracker/locks", "/tracker/locks"),
    ] {
        assert_eq!(
            without_namespace(Path::new(canonical)),
            PathBuf::from(ordinary)
        );
    }
    let unnamed = PathBuf::from(crate::test_native_path::non_utf8_component());
    assert_eq!(without_namespace(&unnamed), unnamed);
    Ok(())
}
