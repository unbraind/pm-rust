//! Argument-vector construction for executable recovery advice.

/// Shell selected for recovery commands and their corresponding nonexecuting parser.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Dialect {
    /// Bourne-family command syntax.
    Posix,
    /// Interactive Windows command processor.
    Cmd,
    /// `PowerShell` literal arguments.
    PowerShell,
}

/// The native-command binder consumes this scalar even if it was quoted.
const PS_STOP_PARSING: &str = "--%";
/// Unary comma wraps the string in a one-member array for native argument binding.
const PS_LITERAL_STOP: &str = "(,'--%')";

impl Dialect {
    /// Resolves an explicitly declared supported shell, then the platform default.
    pub(crate) fn current() -> Self {
        Self::from_name(&std::env::var("PM_COMMAND_SHELL").unwrap_or_default())
    }

    /// Interprets an explicit shell name or uses the compile-time platform default.
    fn from_name(name: &str) -> Self {
        #[cfg(windows)]
        const DEFAULT: Dialect = Dialect::Cmd;
        #[cfg(not(windows))]
        const DEFAULT: Dialect = Dialect::Posix;
        match name.trim().to_ascii_lowercase().as_str() {
            "posix" | "sh" | "bash" | "zsh" => Self::Posix,
            "cmd" | "cmd.exe" => Self::Cmd,
            "powershell" | "pwsh" => Self::PowerShell,
            _ => DEFAULT,
        }
    }

    /// Renders one token, leaving only this shell's bare-token vocabulary unquoted.
    fn quote(self, value: &str) -> String {
        let bare = !value.is_empty()
            && value.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || b"_.:/@=-".contains(&b)
                    || self != Self::Posix && b == b'\\'
            });
        if bare
            && !(self == Self::Posix && value.starts_with('=')
                || self == Self::PowerShell && (value.starts_with('@') || value == "--"))
        {
            return value.to_owned();
        }
        match self {
            Self::Posix if value.contains(['!', '\r', '\n']) || value.ends_with('\\') => {
                format!("'{}'", value.replace('\'', "'\\''"))
            }
            Self::Posix => {
                let mut quoted = String::from("\"");
                for ch in value.chars() {
                    if matches!(ch, '"' | '\\' | '$' | '`') {
                        quoted.push('\\');
                    }
                    quoted.push(ch);
                }
                quoted.push('"');
                quoted
            }
            Self::Cmd => quote_cmd(value),
            // PowerShell's unary comma makes a one-member array in expression mode:
            // https://learn.microsoft.com/powershell/module/microsoft.powershell.core/about/about_operators#comma-operator-
            // The native binder enumerates the array but only consumes a scalar "--%".
            Self::PowerShell if value == PS_STOP_PARSING => PS_LITERAL_STOP.to_owned(),
            Self::PowerShell => format!(
                "'{}'",
                value.chars().fold(String::new(), |mut output, ch| {
                    output.push(ch);
                    if is_apostrophe(ch) {
                        output.push(ch);
                    }
                    output
                })
            ),
        }
    }
}

/// Quotes one argument using the published recovery shell selection.
#[must_use]
pub fn quote_command_arg(value: &str) -> String {
    Dialect::current().quote(value)
}

/// `PowerShell` recognizes the typographic forms as single quotes.
fn is_apostrophe(ch: char) -> bool {
    matches!(ch, '\'' | '‘' | '’' | '‚' | '‛')
}

/// Shell metacharacters that cmd removes a caret from before invoking a native binary.
fn cmd_meta(ch: char) -> bool {
    "()!^\"<>&|".contains(ch)
}

/// Applies Windows argv quoting, then cmd's caret quoting for percent and inner quotes.
fn quote_cmd(value: &str) -> String {
    let value = value.replace("\r\n", " ").replace(['\r', '\n'], " ");
    let mut quoted = String::from("\"");
    let mut slashes = 0;
    for ch in value.chars() {
        if ch == '\\' {
            slashes += 1;
            continue;
        }
        quoted.push_str(&"\\".repeat(if ch == '"' { slashes * 2 + 1 } else { slashes }));
        slashes = 0;
        quoted.push(ch);
    }
    quoted.push_str(&"\\".repeat(slashes * 2));
    quoted.push('"');
    if !value.contains(['"', '%']) {
        return quoted;
    }
    let mut chars = quoted.chars().peekable();
    let mut escaped = String::new();
    while let Some(ch) = chars.next() {
        if cmd_meta(ch) {
            escaped.push('^');
        }
        escaped.push(ch);
        if ch == '%' && !chars.peek().is_some_and(|next| cmd_meta(*next)) {
            escaped.push('^');
        }
    }
    escaped
}

/// Builds bootstrap arguments that preserve a flag-shaped tracker path.
#[doc(hidden)]
#[must_use]
pub fn pm_path_args(path: &str) -> Vec<String> {
    if path.starts_with('-') && path != "-" {
        vec![format!("--pm-path={path}")]
    } else {
        vec!["--pm-path".to_owned(), path.to_owned()]
    }
}

/// Converts one original argument without substituting bytes or admitting a NUL.
#[doc(hidden)]
#[must_use]
pub fn exact_recovery_arg(arg: &std::ffi::OsStr) -> Option<&str> {
    arg.to_str().filter(|value| !value.contains('\0'))
}

/// Builds recovery scope only when the operating-system path is exactly representable.
pub(crate) fn exact_tracker_args(root: &std::path::Path) -> Option<Vec<String>> {
    exact_recovery_arg(root.as_os_str()).map(pm_path_args)
}

/// Names a path the way a command in the current directory takes it, or as it is
/// where no relative path leads to it.
pub(crate) fn path_from_current_directory(target: &std::path::Path) -> String {
    // A tracker is known by its canonical path. Windows spells that one with a namespace
    // prefix and long names, so the directory is compared in the same spelling.
    let absolute = std::env::current_dir()
        .and_then(std::fs::canonicalize)
        .and_then(|from| std::path::absolute(target).map(|target| (from, target)));
    absolute
        .ok()
        .and_then(|(from, target)| {
            relative_path(&without_namespace(&from), &without_namespace(&target))
        })
        .unwrap_or_else(|| without_namespace(target))
        .display()
        .to_string()
}

/// Spells a path as Node does, without the namespace prefix of a canonical Windows path. A
/// volume that has no drive letter has no name outside that namespace, so it keeps the prefix.
fn without_namespace(path: &std::path::Path) -> std::path::PathBuf {
    path.to_str()
        .filter(|text| text.starts_with(r"\\?\UNC\") || text.get(5..6) == Some(":"))
        .map_or_else(
            || path.to_path_buf(),
            |text| crate::pagination::query_root(text).into(),
        )
}

/// Leads from one absolute directory to another path on the same volume.
fn relative_path(from: &std::path::Path, target: &std::path::Path) -> Option<std::path::PathBuf> {
    let (mut from, mut target) = (from.components(), target.components());
    let mut shared = false;
    loop {
        let rest = (from.clone(), target.clone());
        match (from.next(), target.next()) {
            (Some(left), Some(right)) if left == right => shared = true,
            (None, None) => return Some(".".into()),
            _ if !shared => return None,
            _ => {
                return Some(
                    rest.0
                        .map(|_| std::path::Component::ParentDir)
                        .chain(rest.1)
                        .collect(),
                );
            }
        }
    }
}

/// Renders a complete pm invocation, quoting every supplied argument.
#[must_use]
pub fn render_pm_command<I, S>(args: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    render_command("pm", args)
}

/// Renders a recovery command whose arguments require the native binary.
#[doc(hidden)]
#[must_use]
pub fn render_pm_rust_command<I, S>(args: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    render_command("pm-rust", args)
}

/// Quotes arguments for the selected recovery executable.
pub(crate) fn render_command<I, S>(binary: &str, args: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let shell = Dialect::current();
    std::iter::once(binary.to_owned())
        .chain(args.into_iter().map(|arg| shell.quote(arg.as_ref())))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Records the attempted argv in the published form. It is a report, not replay advice:
/// the exact values stay in the argument array beside it.
#[doc(hidden)]
#[must_use]
pub fn record_attempted_command<S: AsRef<str>>(binary: &str, args: &[S]) -> String {
    render_command(binary, args)
}

/// Builds executable advice only for arguments the selected shell can carry exactly.
#[doc(hidden)]
#[must_use]
pub fn replay_command<S: AsRef<str>>(binary: &str, args: &[S]) -> Option<String> {
    replay_for_shell(binary, args, Dialect::current())
}

/// A shell may fold control bytes, and printing their escapes changes the argument.
/// Keep these values exclusively in argv for both structured and human recovery.
fn replay_for_shell<S: AsRef<str>>(binary: &str, args: &[S], shell: Dialect) -> Option<String> {
    let mut command = binary.to_owned();
    for arg in args {
        let value = arg.as_ref();
        if value.chars().any(char::is_control) {
            return None;
        }
        command.push(' ');
        command.push_str(&shell.quote(value));
    }
    Some(command)
}

/// Decodes argument quoting without evaluating shell operators or substitutions.
///
/// This is the inverse of the platform renderer, not a shell interpreter. It
/// permits existing string-only advice to acquire bootstrap scope as an argv.
/// Unclosed quotes or escapes return `None` rather than executable advice.
/// On Windows, a backslash run before `"` emits half as many backslashes:
/// an even run toggles quoting, while an odd run emits a literal quote. Other
/// backslash runs stay literal; unquoted whitespace separates arguments.
#[must_use]
pub fn parse_command_args(text: &str) -> Option<Vec<String>> {
    parse_args(text, false)
}

/// Decodes recovery advice only when it contains a single shell command.
#[doc(hidden)]
#[must_use]
pub fn parse_recovery_command(text: &str) -> Option<Vec<String>> {
    parse_args(text, true)
}

/// Shares quoting rules while distinguishing multiline text from executable advice.
fn parse_args(text: &str, single_command: bool) -> Option<Vec<String>> {
    parse_for_shell(text, single_command, Dialect::current())
}

/// Parses the quoting produced for one declared shell without evaluating expressions.
fn parse_for_shell(text: &str, single_command: bool, shell: Dialect) -> Option<Vec<String>> {
    let mut chars = text.chars().peekable();
    let mut args = Vec::new();
    let mut arg = String::new();
    let mut quote = None;
    let mut started = false;
    while let Some(ch) = chars.next() {
        let line_break = matches!(ch, '\r' | '\n');
        let cmd_operator = shell == Dialect::Cmd && "&|<>()".contains(ch);
        if single_command && quote.is_none() && (line_break || cmd_operator) {
            return None;
        }
        if quote.is_none() && matches!(ch, ' ' | '\t' | '\n') {
            if started {
                push_scalar(&mut args, std::mem::take(&mut arg), shell)?;
                started = false;
            }
            continue;
        }
        if shell == Dialect::Posix
            && quote != Some('\'')
            && ch == '\\'
            && chars.peek() == Some(&'\n')
        {
            chars.next();
            continue;
        }
        if shell == Dialect::Posix
            && ((quote.is_none() && matches!(ch, ';' | '&' | '|' | '<' | '>' | '(' | ')'))
                || (quote != Some('\'') && matches!(ch, '$' | '`')))
        {
            return None;
        }
        if shell == Dialect::Cmd && !started && ch == '^' {
            // A cmd caret escape in generated advice opens a quoted token.
            // Treat a bare caret escape as outside the renderer's grammar.
            arg = decode_caret_argument(&mut chars)?;
            started = true;
            continue;
        }
        if shell == Dialect::PowerShell && !started && ch == '(' {
            args.push(decode_powershell_stop(&mut chars)?);
            continue;
        }
        started = true;
        if shell == Dialect::Posix {
            match (quote, ch) {
                (None, '\'' | '"') => quote = Some(ch),
                (Some(delimiter), ch) if ch == delimiter => quote = None,
                (None | Some('"'), '\\') => {
                    let escaped = chars.next()?;
                    if quote.is_some() && !matches!(escaped, '$' | '`' | '"' | '\\') {
                        arg.push('\\');
                    }
                    arg.push(escaped);
                }
                _ => arg.push(ch),
            }
        } else if shell == Dialect::PowerShell {
            if is_apostrophe(ch) {
                if quote.is_some() && chars.peek().is_some_and(|next| is_apostrophe(*next)) {
                    chars.next();
                    arg.push(ch);
                } else {
                    quote = if quote.is_some() { None } else { Some(ch) };
                }
            } else if quote.is_none() && !ch.is_ascii_alphanumeric() && !"_./@:=\\-".contains(ch) {
                return None;
            } else {
                arg.push(ch);
            }
        } else {
            match ch {
                '"' => quote = if quote.is_some() { None } else { Some('"') },
                '\\' => {
                    let mut count = 1;
                    while chars.peek() == Some(&'\\') {
                        chars.next();
                        count += 1;
                    }
                    if chars.peek() == Some(&'"') {
                        chars.next();
                        arg.push_str(&"\\".repeat(count / 2));
                        if count % 2 == 1 {
                            arg.push('"');
                        } else {
                            quote = if quote.is_some() { None } else { Some('"') };
                        }
                    } else {
                        arg.push_str(&"\\".repeat(count));
                    }
                }
                _ => arg.push(ch),
            }
        }
    }
    if quote.is_some() {
        return None;
    }
    if started {
        push_scalar(&mut args, arg, shell)?;
    }
    Some(args)
}

/// Consumes the remainder of the renderer's fixed array expression, not general syntax.
fn decode_powershell_stop(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<String> {
    for expected in PS_LITERAL_STOP.chars().skip(1) {
        if chars.next() != Some(expected) {
            return None;
        }
    }
    matches!(chars.peek(), None | Some(' ' | '\t' | '\n')).then(|| PS_STOP_PARSING.to_owned())
}

/// Refuses a `PowerShell` scalar that would be consumed by native argument binding.
fn push_scalar(args: &mut Vec<String>, arg: String, shell: Dialect) -> Option<()> {
    if shell == Dialect::PowerShell && arg == PS_STOP_PARSING {
        return None;
    }
    args.push(arg);
    Some(())
}

/// Decodes a canonical caret-quoted argv word, rejecting a spliced command or malformed escape.
fn decode_caret_argument(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<String> {
    if chars.next()? != '"' {
        return None;
    }
    let mut encoded = String::from("^\"");
    let mut decoded = String::from("\"");
    let mut slashes = 0;
    while let Some(ch) = chars.next() {
        encoded.push(ch);
        let literal = if ch == '^' {
            let next = *chars.peek()?;
            if !cmd_meta(next) {
                if decoded.ends_with('%') {
                    continue;
                }
                return None;
            }
            chars.next();
            encoded.push(next);
            next
        } else {
            if cmd_meta(ch) || matches!(ch, '\n' | '\r') {
                return None;
            }
            ch
        };
        decoded.push(literal);
        if literal == '"' && slashes % 2 == 0 {
            if !chars.peek().is_none_or(|next| next.is_whitespace()) {
                return None;
            }
            // The collected text starts with a quote and ends at the first
            // quote after an even backslash run, so it contains one argv word.
            return parse_for_shell(&decoded, false, Dialect::Cmd)
                .and_then(|mut args| args.pop())
                .filter(|value| quote_cmd(value) == encoded);
        }
        slashes = if literal == '\\' { slashes + 1 } else { 0 };
    }
    None
}

#[cfg(test)]
#[path = "../tests/support/command_line_unit.rs"]
mod tests;
