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
        let expected = if cfg!(windows) {
            expected
                .into_iter()
                .map(|token| token.replace('\n', " "))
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
    assert_eq!(parse_command_args("pm \"unterminated"), None);
}

/// POSIX escapes preserve literals without ever evaluating shell syntax.
#[cfg(not(windows))]
#[test]
fn round15_posix_decoder_edges() {
    for (text, args) in [
        ("pm 'single quoted'", vec!["pm", "single quoted"]),
        ("pm \"a\\qb\"", vec!["pm", "a\\qb"]),
        ("pm a\\ b", vec!["pm", "a b"]),
        ("pm a\\\nb", vec!["pm", "ab"]),
        ("pm \"a\\\nb\"", vec!["pm", "ab"]),
        ("pm 'a\\b'", vec!["pm", "a\\b"]),
    ] {
        assert_eq!(
            parse_command_args(text),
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
        assert_eq!(parse_command_args(input), None);
    }
    assert_eq!(parse_command_args("\\\n"), Some(vec![]));
    assert_eq!(parse_command_args("pm trailing\\"), None);
    assert_eq!(parse_command_args("pm 'unclosed"), None);
}

/// Concrete commands preserve every argument when parsed by the platform's POSIX shell.
#[cfg(unix)]
#[test]
fn round15_posix_shell_argument_round_trip() -> Result<(), Box<dyn std::error::Error>> {
    for value in corpus::VALUES {
        let args = ["--pm-path", value, "comment", value, "--message", value];
        corpus::assert_shell_args(
            &render_pm_command(args),
            &std::iter::once("pm").chain(args).collect::<Vec<_>>(),
        )?;
    }
    Ok(())
}

/// Windows halves backslashes before a quote: even runs toggle quoting, odd runs escape it.
#[cfg(windows)]
#[test]
fn round19_windows_decoder_edges() {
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
            parse_command_args(text),
            Some(args.into_iter().map(str::to_owned).collect()),
            "{text}"
        );
    }
    assert_eq!(parse_command_args(r#"pm a\\"b"#), None);
    assert_eq!(parse_command_args(r#"pm "a\\"b""#), None);
}

/// Strict Windows recovery accepts quoted operators only as argument data.
#[cfg(windows)]
#[test]
fn windows_recovery_rejects_unquoted_command_operators() {
    for operator in ["&&", "&", "||", "|", "<", ">", "(", ")"] {
        let unquoted = format!("pm get first {operator} pm get second");
        assert!(parse_recovery_command(&unquoted).is_none(), "{unquoted}");
        assert!(parse_command_args(&unquoted).is_some(), "{unquoted}");
        let quoted = format!(r#"pm get "{operator}""#);
        assert_eq!(
            parse_recovery_command(&quoted),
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
