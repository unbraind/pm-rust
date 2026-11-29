//! Credential projection shared by every native command refusal.

use std::collections::HashSet;

use serde_json::Value;
#[cfg(test)]
#[path = "../tests/support/refusal_corpus.rs"]
mod corpus;

/// Published replacement token and replay instruction.
const REDACTED: &str = "[redacted]";
/// Recovery advice is withheld until the caller restores its own credentials.
pub const RESTORE: &str = "URL credentials in this invocation were replaced with [redacted]; restore them before replaying any command shown here.";

thread_local! {
    /// Private credential spans retained only for the current CLI invocation.
    static CLI_USERINFO: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
}

/// Runs the CLI renderer with private enrollment for copies in command recovery.
pub fn with_cli_projection<T>(run: impl FnOnce() -> T) -> T {
    struct Restore(Option<Vec<String>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CLI_USERINFO.replace(self.0.take());
        }
    }
    let _restore = Restore(CLI_USERINFO.replace(Some(Vec::new())));
    run()
}

/// Keeps a rejected identity's sensitive span available for CLI recovery projection.
pub(crate) fn enroll_rejected_identity(identity: &str, span: &str) {
    CLI_USERINFO.with_borrow_mut(|scope| {
        if let Some(enrolled) = scope {
            enrolled.push(span.to_owned());
            // The admission span can extend past the URL authority. Enroll its
            // userinfo independently so short copies of the password are masked.
            enrolled.extend(
                userinfos(identity)
                    .into_iter()
                    .map(|(start, end)| identity[start..end].to_owned()),
            );
        }
    });
}

/// Finds every explicit URL scheme without consuming neighboring URLs or their separators.
fn url_schemes(text: &str) -> Vec<(usize, usize)> {
    let mut schemes = Vec::new();
    for (colon, _) in text.match_indices(':') {
        if !text[colon..].starts_with("://") && !text[colon..].starts_with(":\\\\") {
            continue;
        }
        let scheme = text[..colon]
            .rsplit(|ch: char| !ch.is_ascii_alphanumeric() && !matches!(ch, '+' | '-' | '.'))
            .next()
            .unwrap_or_default();
        if let Some(first) = scheme.find(|ch: char| ch.is_ascii_alphabetic()) {
            schemes.push((colon - scheme.len() + first, colon + 3));
        }
    }
    schemes
}

/// Recognizes a completed public port or IPv6 authority before a neighboring URL.
fn public_authority(prefix: &str) -> bool {
    let authority = prefix
        .split(['/', '\\', '?', '#'])
        .next()
        .unwrap_or_default()
        .trim_end_matches([',', ';']);
    if authority.starts_with('[') {
        return completed_authority(authority);
    }
    authority.split_once(':').is_some_and(|(host, port)| {
        valid_port(port)
            && host
                .strip_suffix('.')
                .unwrap_or(host)
                .split('.')
                .all(valid_host_label)
    })
}

/// Removes a closing or opening quote, including its escapes in rendered command text.
fn before_quote(text: &str) -> &str {
    text.strip_suffix(['\'', '"'])
        .map_or(text, |prefix| prefix.trim_end_matches('\\'))
}

/// Checks a neighboring network URL's destination without enrolling its userinfo.
fn has_network_destination(scheme: &str, following: &str, adjacent: bool) -> bool {
    // These are the network schemes recognized by the identity projection.
    if !["http", "https", "ws", "wss", "ftp"]
        .iter()
        .any(|known| scheme.eq_ignore_ascii_case(known))
    {
        return false;
    }
    let word = following.split(whitespace).next().unwrap_or_default();
    // Commas, semicolons and apostrophes are valid userinfo. A new scheme
    // after a list separator ends this lookahead before a third URL's host.
    let end = url_schemes(word)
        .into_iter()
        .find(|(start, _)| word[..*start].ends_with([',', ';']))
        .map_or(word.len(), |(start, _)| start - 1);
    let token = &word[..end];
    let host = |tail: &str| {
        let authority = tail
            .split(['/', '\\', '?', '#'])
            .next()
            .unwrap_or_default()
            .trim_end_matches(['\'', '"']);
        completed_authority(authority)
            || (adjacent && (valid_host_label(authority) || public_authority(authority)))
    };
    host(token) || token.rsplit_once('@').is_some_and(|(_, tail)| host(tail))
}

/// Distinguishes a following URL from a scheme inside a password.
fn separated_public_url(prefix: &str, scheme: &str, following: &str) -> bool {
    let separator = |ch| whitespace(ch) || matches!(ch, ',' | ';');
    // With intervening prose or quoting, require evidence on both sides.
    // A bare nested scheme followed by a password tail and @ stays private.
    let before_next = before_quote(prefix);
    if !before_next.ends_with(separator) {
        return false;
    }
    let previous = before_next.trim_end_matches(separator);
    let first_token = previous.split(whitespace).next().unwrap_or_default();
    let first = before_quote(first_token);
    let adjacent = first_token == previous;
    let quoted_pair = first != first_token && before_next != prefix;
    let host = first
        .split(['/', '\\', '?', '#'])
        .next()
        .unwrap_or_default();
    let port_or_ipv6 = public_authority(first);
    let complete_host = completed_authority(host);
    (port_or_ipv6 || complete_host)
        && (quoted_pair
            || (port_or_ipv6 && complete_host && adjacent)
            || has_network_destination(scheme, following, adjacent))
}

/// Recognizes the owner's completed-authority boundary before whitespace in free text.
fn completed_authority(token: &str) -> bool {
    let host = if let Some(bracketed) = token.strip_prefix('[') {
        let Some((address, suffix)) = bracketed.split_once(']') else {
            return false;
        };
        return address.parse::<std::net::Ipv6Addr>().is_ok()
            && (suffix.is_empty() || suffix.strip_prefix(':').is_some_and(valid_port));
    } else if let Some((host, port)) = token.rsplit_once(':') {
        if !valid_port(port) {
            return false;
        }
        host
    } else {
        token
    };
    let host = host.strip_suffix('.').unwrap_or(host);
    !host.contains([':', '[', ']'])
        && (host.eq_ignore_ascii_case("localhost")
            || (host.contains('.') && host.split('.').all(valid_host_label)))
}

/// A hostname label can contain interior hyphens between letters or digits.
fn valid_host_label(label: &str) -> bool {
    label.starts_with(char::is_alphanumeric)
        && label.ends_with(char::is_alphanumeric)
        && label.chars().all(|ch| ch.is_alphanumeric() || ch == '-')
}

/// Invalid or empty ports leave the authority unresolved and therefore private.
fn valid_port(port: &str) -> bool {
    !port.is_empty()
        && port.bytes().all(|byte| byte.is_ascii_digit())
        && port.parse::<u16>().is_ok()
}

/// Finds userinfo in every URL, allowing slash-bearing passwords under the GH-1707 rule.
fn userinfos(text: &str) -> Vec<(usize, usize)> {
    let schemes = url_schemes(text);
    let mut spans = Vec::new();
    for (index, &(scheme, start)) in schemes.iter().enumerate() {
        if spans.last().is_some_and(|&(_, end)| scheme < end) {
            continue;
        }
        let mut stop = schemes.get(index + 1).map_or(text.len(), |next| next.0);
        let prefix = &text[start..stop];
        if let Some(&(_, next_start)) = schemes.get(index + 1)
            && !prefix.contains('@')
            && !separated_public_url(prefix, &text[stop..next_start - 3], &text[next_start..])
            && prefix[..prefix.find('/').unwrap_or(prefix.len())].contains(':')
            && let Some(at) = text[start..].find('@')
        {
            // A scheme inside an unresolved password is credential data, not a new URL.
            stop = schemes[index + 1..]
                .iter()
                .find(|next| next.0 > start + at)
                .map_or(text.len(), |next| next.0);
        }
        let mut credential_at = None;
        for (offset, ch) in text[start..stop].char_indices() {
            if ch == '@' {
                credential_at = Some(offset);
            } else if whitespace(ch)
                && let Some(at) = credential_at.take()
            {
                let host = text[start + at + 1..start + offset]
                    .split(['/', '?', '#'])
                    .next()
                    .unwrap_or_default();
                if completed_authority(host) {
                    // Public prose after this completed host cannot extend URL userinfo.
                    stop = start + offset;
                    break;
                }
            }
        }
        let remaining = &text[start..stop];
        let first_end = remaining
            .find(|ch| whitespace(ch) || matches!(ch, '/' | '?' | '#' | '@'))
            .unwrap_or(remaining.len());
        if remaining
            .find(whitespace)
            .zip(remaining.find('@'))
            .is_some_and(|(space, at)| space < at)
            && completed_authority(&remaining[..first_end])
        {
            // Only this URL ends here; subsequent schemes are still independently scanned.
            continue;
        }
        let candidate = &text[start..stop];
        let boundary = candidate.find(['/', '?', '#']).unwrap_or(candidate.len());
        let authority = &candidate[..boundary];
        let before_slash = &candidate[..candidate.find('/').unwrap_or(candidate.len())];
        let end = authority
            .rfind('@')
            .or_else(|| {
                // A percent-encoded separator in an authority with a password is private too.
                let authority = authority.split(whitespace).next().unwrap_or_default();
                let (userinfo, _) = authority.rsplit_once("%40")?;
                userinfo.contains(':').then_some(userinfo.len())
            })
            .or_else(|| {
                before_slash
                    .contains(':')
                    .then(|| candidate.rfind('@'))
                    .flatten()
            });
        let Some(end) = end.filter(|end| *end > 0) else {
            continue;
        };
        spans.push((start, start + end));
    }
    spans
}

/// Replaces every URL's userinfo while preserving public URLs and surrounding text.
fn redact_token(token: &str) -> String {
    let mut output = String::new();
    let mut copied = 0;
    for (start, end) in userinfos(token) {
        output.push_str(&token[copied..start]);
        output.push_str(REDACTED);
        copied = end;
    }
    output.push_str(&token[copied..]);
    output
}

/// Lowercases without shifting JavaScript UTF-16 offsets.
fn lower(text: &str) -> Vec<u16> {
    let lowered = text.to_lowercase();
    if lowered.encode_utf16().count() == text.encode_utf16().count() {
        return lowered.encode_utf16().collect();
    }
    text.chars()
        .map(|ch| {
            let lowered: String = ch.to_lowercase().collect();
            if lowered.encode_utf16().count() == ch.len_utf16() {
                lowered
            } else {
                ch.to_string()
            }
        })
        .collect::<String>()
        .encode_utf16()
        .collect()
}

/// Matches JavaScript's whitespace grammar for token projection and short passwords.
fn whitespace(ch: char) -> bool {
    matches!(
        ch,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// Treats UTF-16 letters, digits and surrogate units as word data for complete short matches.
fn word_unit(unit: u16) -> bool {
    char::from_u32(u32::from(unit)).is_none_or(|ch| ch.is_alphanumeric() || ch == '_')
}

/// Quotes a fragment with Windows backslash rules on every host.
fn windows_spelling(span: &str) -> String {
    let mut output = String::new();
    let mut pending = 0;
    for ch in span.chars() {
        if ch == '\\' {
            pending += 1;
        } else {
            output.push_str(&"\\".repeat(if ch == '"' { pending * 2 + 1 } else { pending }));
            output.push(ch);
            pending = 0;
        }
    }
    output.push_str(&"\\".repeat(pending));
    output
}

/// Syntax positions that remain intact when projecting executable guidance.
#[derive(Default)]
struct FixedArguments {
    /// The command verb, including the item namespace if present.
    command: std::ops::Range<usize>,
    /// Real option positions and their original spellings.
    options: Vec<(usize, String)>,
    /// The option delimiter when it was not consumed as a value.
    delimiter: Option<usize>,
}

/// Bounded registered credential fragments prevent re-escaped userinfo echoes.
struct Credentials {
    /// Whether the original invocation carried URL userinfo.
    carried: bool,
    /// Fixed-width UTF-16 windows from original and escaped credential components.
    fragments: HashSet<Vec<u16>>,
    /// Complete username spellings and passwords that cannot form a full window.
    short: Vec<Vec<u16>>,
    /// Window width and sampling stride share the published registration bound.
    width: usize,
}

impl Credentials {
    /// Registers credentials supplied by the invocation and persisted refusal provenance.
    fn new(args: &[String], holder: Option<&str>) -> Self {
        let spans = Self::spans(args, holder);
        CLI_USERINFO
            .with_borrow(|scope| Self::from_spans(spans.iter().chain(scope.iter().flatten())))
    }

    /// Collects userinfo without interpreting public recovery text as an asserted identity.
    fn spans(args: &[String], holder: Option<&str>) -> Vec<String> {
        let mut spans = Vec::new();
        for token in args {
            for (start, end) in userinfos(token) {
                spans.push(token[start..end].to_owned());
            }
        }
        if let Some(holder) = holder
            && let Some((start, end)) = crate::ownership::identity_userinfo(holder)
        {
            spans.push(holder[start..end].to_owned());
            spans.extend(
                userinfos(holder)
                    .into_iter()
                    .map(|(start, end)| holder[start..end].to_owned()),
            );
        }
        spans
    }

    /// Indexes only the already identified sensitive spans.
    fn from_spans<'a>(spans: impl Iterator<Item = &'a String>) -> Self {
        let mut spellings = HashSet::new();
        let mut carried = false;
        for span in spans {
            carried = true;
            let span = span.as_str();
            if span == REDACTED {
                continue;
            }
            let (username, password) = span
                .split_once(':')
                .map_or((span, None), |(username, password)| {
                    (username, Some(password))
                });
            let mut secrets = Vec::new();
            if !username.is_empty() {
                secrets.push((username, true));
            }
            if let Some(password) = password.filter(|password| !password.is_empty()) {
                secrets.push((password, false));
            }
            // Whole-identity admission can cover a public host followed by prose.
            // Keep its complete spelling private without indexing public hostname fragments.
            if let Some((first, _)) = span.split_once(whitespace)
                && !completed_authority(first)
            {
                secrets.push((span, false));
            }
            for (secret, username) in secrets {
                let escaped: String = secret
                    .chars()
                    .flat_map(|ch| {
                        if matches!(ch, '"' | '\\' | '$' | '`') {
                            vec!['\\', ch]
                        } else {
                            vec![ch]
                        }
                    })
                    .collect();
                let json = crate::stringify_json(&Value::String(secret.to_owned()), false);
                for spelling in [
                    secret.to_owned(),
                    escaped,
                    windows_spelling(secret),
                    json[1..json.len() - 1].to_owned(),
                ] {
                    spellings.insert((lower(&spelling), username));
                }
            }
        }
        let positions: usize = spellings
            .iter()
            .filter(|(_, username)| !username)
            .map(|(spelling, _)| spelling.len().saturating_sub(5) + 1)
            .sum();
        let stride = positions.div_ceil(65_536).max(1);
        let width = stride.max(6);
        let mut fragments = HashSet::new();
        let mut short = Vec::new();
        for (spelling, username) in spellings {
            if username || spelling.len() < width {
                // Whole username spellings must not hide shared public hostname suffixes.
                // Short components retain the existing complete-token boundary.
                short.push(spelling);
            } else {
                for index in (0..=spelling.len() - width).step_by(stride) {
                    fragments.insert(spelling[index..index + width].to_vec());
                }
                fragments.insert(spelling[spelling.len() - width..].to_vec());
            }
        }
        Self {
            carried,
            fragments,
            short,
            width,
        }
    }

    /// Projects registered fragments before scanning whitespace-delimited URL tokens.
    fn text(&self, text: &str, token: bool) -> String {
        let text = if token || !userinfos(text).is_empty() {
            redact_token(text)
        } else {
            text.to_owned()
        };
        let folded = lower(&text);
        let units: Vec<_> = text.encode_utf16().collect();
        let mut covered = vec![false; units.len()];
        for (index, window) in folded.windows(self.width).enumerate() {
            if self.fragments.contains(window) {
                covered[index..index + self.width].fill(true);
            }
        }
        for spelling in &self.short {
            let complete_only =
                spelling.len() < 6 && !String::from_utf16_lossy(spelling).chars().any(whitespace);
            for (index, window) in folded.windows(spelling.len()).enumerate() {
                // Short complete matches must not consume public words such as
                // "https" or "package" when a registered password is just "p".
                let end = index + spelling.len();
                let complete =
                    (index == 0 || !word_unit(spelling[0]) || !word_unit(folded[index - 1]))
                        && (end == folded.len()
                            || !word_unit(spelling[spelling.len() - 1])
                            || !word_unit(folded[end]));
                if window == spelling && (!complete_only || complete) {
                    covered[index..index + spelling.len()].fill(true);
                }
            }
        }
        let mut projected = Vec::new();
        for (index, unit) in units.into_iter().enumerate() {
            if !covered[index] {
                projected.push(unit);
            } else if index == 0 || !covered[index - 1] {
                projected.extend(REDACTED.encode_utf16());
            }
        }
        let text = String::from_utf16_lossy(&projected);
        let mut output = String::new();
        for part in text.split_inclusive(whitespace) {
            let token = part.trim_end_matches(whitespace);
            output.push_str(&redact_token(token));
            output.push_str(&part[token.len()..]);
        }
        output
    }

    /// Identifies the command and declared option spellings without mistaking values for flags.
    fn fixed_arguments(values: &[Value]) -> FixedArguments {
        let args = values
            .iter()
            .map(|value| value.as_str().unwrap_or_default().to_owned())
            .collect::<Vec<_>>();
        let invocation = crate::invocation::Invocation::parse(&args);
        let options = invocation
            .options
            .into_iter()
            .filter(|option| option.declared)
            .map(|option| {
                let token = args[option.start].as_str();
                let name = token.split_once('=').map_or(token, |(name, _)| name);
                (option.start, name.to_owned())
            })
            .collect();
        FixedArguments {
            command: invocation.command_tokens,
            options,
            delimiter: invocation.delimiter,
        }
    }

    /// Projects argument values while preserving declared commands and option names.
    fn arguments(&self, values: &mut [Value], fixed: &FixedArguments) {
        let mut options = fixed.options.iter().peekable();
        for (index, value) in values.iter_mut().enumerate() {
            if let Some((_, name)) = options.next_if(|(start, _)| *start == index) {
                if let Some((_, attached)) = value.as_str().and_then(|token| token.split_once('='))
                {
                    *value = Value::String(format!("{name}={}", self.text(attached, true)));
                }
            } else if !fixed.command.contains(&index) && fixed.delimiter != Some(index) {
                self.value(value, true, false, false);
            }
        }
    }

    /// Projects executable advice without changing its verb or option names.
    fn next_steps(&self, steps: &mut [Value]) {
        for step in steps {
            if let Some(text) = step.as_str()
                && let Some((binary @ ("pm" | "pm-rust"), command)) = text.split_once(' ')
                && let Some(args) = crate::command_line::parse_recovery_command(command)
            {
                let mut values: Vec<_> = args.iter().cloned().map(Value::String).collect();
                let fixed = Self::fixed_arguments(&values);
                self.arguments(&mut values, &fixed);
                let projected = || values.iter().filter_map(Value::as_str);
                if !projected().eq(args.iter().map(String::as_str)) {
                    *step = Value::String(crate::command_line::render_command(binary, projected()));
                }
            } else {
                self.value(step, false, false, false);
            }
        }
    }

    /// Leaves a reported option name intact when the invocation identifies it as fixed.
    fn provided_fields(&self, fields: &mut [Value], options: &[(usize, String)]) {
        for field in fields {
            if !options.iter().any(|(_, name)| field.as_str() == Some(name)) {
                self.value(field, true, false, false);
            }
        }
    }

    /// Recurses through typed values, preserving schema keys and fixed contract identifiers.
    fn value(&self, value: &mut Value, token: bool, producer: bool, schema: bool) {
        match value {
            Value::String(text) if text != RESTORE => *text = self.text(text, token),
            Value::Array(values) => {
                for value in values {
                    self.value(value, token, producer, schema);
                }
            }
            Value::Object(values) => {
                let fixed = match values.get("normalized_args").and_then(Value::as_array) {
                    Some(args) if schema => Self::fixed_arguments(args),
                    _ => FixedArguments::default(),
                };
                let mut projected = serde_json::Map::new();
                for (key, mut value) in std::mem::take(values) {
                    if schema
                        && matches!(
                            key.as_str(),
                            "code"
                                | "original_code"
                                | "type"
                                | "recovery_mode"
                                | "option_scope"
                                | "diagnostic_class"
                        )
                        && value.is_string()
                    {
                        projected.insert(key, value);
                        continue;
                    }
                    let safe_key = if producer {
                        self.text(&key, false)
                    } else {
                        key.clone()
                    };
                    let mut unique = safe_key.clone();
                    let mut suffix = 2;
                    while projected.contains_key(&unique) {
                        unique = format!("{safe_key} ({suffix})");
                        suffix += 1;
                    }
                    match (schema, key.as_str(), value.as_array_mut()) {
                        (true, "normalized_args", Some(args)) => {
                            self.arguments(args, &fixed);
                        }
                        (true, "next_steps", Some(steps)) => self.next_steps(steps),
                        (true, "provided_fields", Some(fields)) => {
                            self.provided_fields(fields, &fixed.options);
                        }
                        _ => {
                            let token = token
                                || matches!(
                                    key.as_str(),
                                    "normalized_args"
                                        | "suggested_retry_args"
                                        | "provided_fields"
                                        | "parsed_positionals"
                                        | "normalizedInvocationArgs"
                                        | "providedOptionFlags"
                                        | "suggestedRetryArgs"
                                );
                            self.value(
                                &mut value,
                                token,
                                producer || key == "details",
                                schema && key == "recovery",
                            );
                        }
                    }
                    projected.insert(unique, value);
                }
                *values = projected;
            }
            _ => {}
        }
    }
}

/// Redacts fallback parser and runtime diagnostics with the same credential registry.
#[must_use]
pub fn diagnostic(text: &str, raw: &[String]) -> String {
    let mut sources = raw.to_vec();
    collect_credential_sources(&Value::String(text.to_owned()), &mut sources);
    Credentials::new(&sources, None).text(text, false)
}

/// Projects the public SDK fields before constructing a structured refusal.
pub(crate) fn sdk_fields(
    detail: String,
    mut context: Value,
    holder: Option<&str>,
) -> (String, Value) {
    let mut sources = Vec::new();
    collect_credential_sources(&context, &mut sources);
    if !userinfos(&detail).is_empty() {
        sources.push(detail.clone());
    }
    let spans = Credentials::spans(&sources, holder);
    if spans.is_empty() {
        return (detail, context);
    }
    let credentials = Credentials::from_spans(spans.iter());
    CLI_USERINFO.with_borrow_mut(|scope| {
        if let Some(enrolled) = scope {
            enrolled.extend(spans);
        }
    });
    credentials.value(&mut context, false, false, true);
    (credentials.text(&detail, false), context)
}

/// Registers credential-bearing producer strings before any copied fragment is projected.
fn collect_credential_sources(value: &Value, sources: &mut Vec<String>) {
    match value {
        Value::String(text) => {
            if !userinfos(text).is_empty() {
                sources.push(text.clone());
            }
        }
        Value::Array(values) => {
            for value in values {
                collect_credential_sources(value, sources);
            }
        }
        Value::Object(fields) => {
            for (key, value) in fields {
                if !userinfos(key).is_empty() {
                    sources.push(key.clone());
                }
                collect_credential_sources(value, sources);
            }
        }
        _ => {}
    }
}

/// Redacts every refusal field once, before either JSON or human rendering.
pub fn redact(payload: &mut Value, raw: &[String]) {
    let mut sources = raw.to_vec();
    collect_credential_sources(payload, &mut sources);
    let original = payload.clone();
    let stored_holder = (original["code"] == "already_claimed_by")
        .then(|| original["claimed_by"].as_str())
        .flatten();
    let credentials = Credentials::new(&sources, stored_holder);
    if let Some(holder) = stored_holder
        && let std::borrow::Cow::Owned(safe) = crate::AuthorIdentity::redact_credentials(holder)
    {
        payload["claimed_by"] = Value::String(safe.clone());
        for field in ["title", "detail"] {
            if let Some(text) = original[field].as_str() {
                payload[field] = Value::String(text.replace(holder, &safe));
            }
        }
    }
    credentials.value(payload, false, false, true);
    if !payload.is_object() {
        return;
    }
    if credentials.carried {
        if payload["recovery"].get("attempted_command").is_some()
            && let Some(values) = payload["recovery"]["normalized_args"].as_array()
        {
            let args = values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>();
            let command = if original["recovery"]["attempted_command"]
                .as_str()
                .is_some_and(|command| command.starts_with("pm-rust "))
            {
                crate::render_pm_rust_command(&args)
            } else {
                crate::render_pm_command(&args)
            };
            payload["recovery"]["attempted_command"] = Value::String(command.clone());
            if let Some(examples) = payload.get_mut("examples").and_then(Value::as_array_mut) {
                for (before, after) in original["examples"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .zip(examples)
                {
                    if before == &original["recovery"]["attempted_command"] {
                        *after = Value::String(command.clone());
                    }
                }
            }
        }
        // A stored holder can be redacted without making a clean invocation unreplayable.
        if original["code"] == "already_claimed_by"
            && stored_holder
                .and_then(crate::ownership::identity_userinfo)
                .is_some()
            && original["recovery"].get("suggested_retry").is_none()
            && original["recovery"].get("suggested_retry_args").is_none()
            && original["recovery"] == payload["recovery"]
            && original["examples"] == payload["examples"]
            && original["next_steps"] == payload["next_steps"]
            && raw.iter().all(|token| userinfos(token).is_empty())
        {
            return;
        }
        if let Some(recovery) = payload.get_mut("recovery").and_then(Value::as_object_mut) {
            recovery.shift_remove("suggested_retry");
            recovery.shift_remove("suggested_retry_args");
        }
        let mut steps = vec![Value::String(RESTORE.to_owned())];
        steps.extend(
            payload["next_steps"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|step| step.as_str() != Some(RESTORE))
                .cloned(),
        );
        payload["next_steps"] = Value::Array(steps);
        if original.get("next_steps").is_none() {
            // The assignment above guarantees the object and steps array.
            let steps = payload["next_steps"].clone();
            let mut ordered = serde_json::Map::new();
            for (key, value) in payload.as_object().into_iter().flatten() {
                if key == "next_steps" {
                    continue;
                }
                if key == "exit_code" {
                    ordered.insert("next_steps".to_owned(), steps.clone());
                }
                ordered.insert(key.clone(), value.clone());
            }
            ordered.entry("next_steps".to_owned()).or_insert(steps);
            *payload = Value::Object(ordered);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A completed credential host cannot enroll a later public email as password material.
    #[test]
    fn round17_email_boundary_preserves_password_registration() {
        for &(input, expected) in corpus::EMAIL_AFTER_CREDENTIALS
            .iter()
            .chain(corpus::NEIGHBORING_URLS)
        {
            assert_eq!(diagnostic(input, &[]), expected);
            for persisted in [false, true] {
                let raw = if persisted {
                    vec![]
                } else {
                    vec![input.to_owned()]
                };
                let mut payload = json!({"detail":input,"claimed_by":input,"recovery":{"normalized_args":["--message",input],"attempted_command":"placeholder","suggested_retry":"pm --help"}});
                redact(&mut payload, &raw);
                assert_eq!(payload["detail"], expected);
                assert_eq!(payload["claimed_by"], expected);
                assert_eq!(payload["recovery"]["normalized_args"][1], expected);
                assert_eq!(
                    payload["recovery"].get("suggested_retry").is_none(),
                    input != expected
                );
            }
        }
    }

    /// Direct SDK refusal details and context keep the same boundaries as CLI recovery.
    #[test]
    fn neighboring_urls_in_sdk_fields() {
        for &(input, expected) in corpus::NEIGHBORING_URLS {
            let (detail, context) =
                sdk_fields(input.to_owned(), json!({"details":{"source":input}}), None);
            assert_eq!(detail, expected, "{input}");
            assert_eq!(context["details"]["source"], expected, "{input}");
        }
    }

    /// Both userinfo components enroll copies while short spellings preserve public words.
    #[test]
    fn round16_userinfo_components_share_registration() {
        for &(url, message, expected) in corpus::USERINFO_COMPONENTS {
            let credentials = Credentials::new(&[url.to_owned()], None);
            assert_eq!(credentials.text(message, false), expected, "{url}");
            for source_in_args in [false, true] {
                let mut raw = vec![
                    "claim".to_owned(),
                    "sample-own".to_owned(),
                    "--message".to_owned(),
                    message.to_owned(),
                ];
                if source_in_args {
                    raw.push(url.to_owned());
                }
                let mut payload = json!({"claimed_by":url,"details":{"message":message},"recovery":{"normalized_args":raw,"attempted_command":"placeholder","suggested_retry":"pm claim sample-own"}});
                redact(&mut payload, &raw);
                assert_eq!(payload["details"]["message"], expected);
                assert_eq!(payload["recovery"]["normalized_args"][3], expected);
                assert!(payload["recovery"]["normalized_args"].is_array());
                let expected_args = payload["recovery"]["normalized_args"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                assert_eq!(
                    payload["recovery"]["attempted_command"],
                    crate::render_pm_command(&expected_args)
                );
            }
        }
    }

    /// Stored errors enroll both components without any credential-bearing invocation argument.
    #[test]
    fn round16_stored_userinfo_components() {
        for &(url, message, expected) in corpus::USERINFO_COMPONENTS {
            for prefix in [
                "duplicate id",
                "invalid document",
                "lock owner",
                "invalid history",
            ] {
                assert_eq!(
                    diagnostic(&format!("{prefix}: {url} copied {message}"), &[]),
                    format!("{prefix}: https://[redacted]@host.invalid copied {expected}")
                );
            }
        }
    }

    /// Registration and every projection share one mirrored authority corpus.
    #[test]
    fn round11_authority_registration_and_projection_corpus() {
        for &(input, expected) in corpus::AUTHORITIES {
            for &prefix in corpus::DECORATIONS {
                let source = format!("{prefix}{input}");
                let expected = format!("{prefix}{expected}");
                let private = source != expected;
                let credentials = Credentials::new(std::slice::from_ref(&source), None);
                assert_eq!(credentials.carried, private, "registration: {source}");
                assert_eq!(redact_token(&source), expected, "projection: {source}");
                for raw in [vec![], vec![source.clone()]] {
                    let mut payload = json!({"claimed_by":source,"details":{"title":source},"recovery":{"normalized_args":["claim","sample-own",source],"attempted_command":"placeholder","suggested_retry":"pm claim sample-own","suggested_retry_args":["claim","sample-own"]}});
                    redact(&mut payload, &raw);
                    assert_eq!(payload["claimed_by"], expected);
                    assert_eq!(payload["details"]["title"], expected);
                    assert_eq!(payload["recovery"]["normalized_args"][2], expected);
                    assert_eq!(
                        payload["recovery"].get("suggested_retry").is_none(),
                        private
                    );
                }
            }
        }
    }

    /// Registration sees the URL before later whitespace and hides copies in every field.
    #[test]
    fn round12_copied_slash_passwords() {
        for &(input, expected) in corpus::COPIED_PASSWORDS {
            for &prefix in corpus::DECORATIONS {
                let source = format!("{prefix}{input}");
                let expected = format!("{prefix}{expected}");
                for raw in [
                    vec![],
                    vec!["comment".to_owned(), "--message".to_owned(), source.clone()],
                ] {
                    let mut payload = json!({"claimed_by":source,"details":{"title":source},"recovery":{"normalized_args":["comment","--message",source],"attempted_command":"placeholder"}});
                    redact(&mut payload, &raw);
                    assert_eq!(payload["claimed_by"], expected);
                    assert_eq!(payload["details"]["title"], expected);
                    assert_eq!(payload["recovery"]["normalized_args"][2], expected);
                    assert!(!payload.to_string().contains("443/secret"));
                }
            }
        }
    }

    /// Public prose must not register credentials or suppress executable retry advice.
    #[test]
    fn round11_public_prose_preserves_retry() {
        for &(input, expected) in corpus::AUTHORITIES
            .iter()
            .filter(|(input, expected)| input == expected)
        {
            for &prefix in corpus::DECORATIONS {
                let source = format!("{prefix}{input}");
                assert!(
                    !Credentials::new(std::slice::from_ref(&source), None).carried,
                    "{source}"
                );
                let mut payload = json!({"claimed_by":source,"recovery":{"suggested_retry":"pm claim sample-own","suggested_retry_args":["claim","sample-own"]}});
                let original = payload.clone();
                redact(&mut payload, std::slice::from_ref(&source));
                assert_eq!(payload, original, "{expected}");
            }
        }
    }

    /// Bare and decorated URLs share one credential corpus across persisted fields and recovery.
    #[test]
    fn round10_decorated_userinfo_corpus() {
        for userinfo in [
            "stored user",
            "stored\tuser",
            "stored user name",
            "stored",
            "user:stored password",
            "user:secret",
            "user:secret,value://tail",
        ] {
            for prefix in ["", "Gate: ", "Comment: ", "Close reason: "] {
                let source = format!("{prefix}https://{userinfo}@host.invalid");
                let expected = format!("{prefix}https://[redacted]@host.invalid");
                let mut payload = json!({"details":{"title":source,"comments":[{"text":source}],"close_reason":source},"detail":source,"recovery":{"normalized_args":["comment","sample-own",source],"attempted_command":"placeholder"}});
                redact(&mut payload, &[]);
                assert_eq!(payload["details"]["title"], expected);
                assert_eq!(payload["details"]["comments"][0]["text"], expected);
                assert_eq!(payload["details"]["close_reason"], expected);
                assert_eq!(payload["detail"], expected);
                assert_eq!(payload["recovery"]["normalized_args"][2], expected);
                assert!(
                    !payload["recovery"]["attempted_command"]
                        .as_str()
                        .unwrap_or_default()
                        .contains(userinfo)
                );
            }
        }
        for prefix in ["", "Gate: ", "Comment: ", "Close reason: "] {
            for public in [
                "https://host.invalid and user@example.invalid",
                "https://localhost and contact user@example.invalid",
                "https://host.invalid/path and user@example.invalid",
                "https://www.npmjs.com/package/@scope/x",
                "user@example.invalid",
            ] {
                let source = format!("{prefix}{public}");
                let mut payload = json!({"details":{"text":source},"recovery":{"normalized_args":["comment","sample-own",source],"attempted_command":"placeholder"}});
                // Producer fields, not invocation arguments, must distinguish public prose.
                redact(&mut payload, &[]);
                assert_eq!(payload["details"]["text"], source);
                assert_eq!(payload["recovery"]["normalized_args"][2], source);
            }
        }
    }

    /// Complete registered short passwords are private; unrelated short arguments remain public.
    #[test]
    fn round9_short_registered_passwords() {
        for password in [
            "q", "p", "abc", "abc12", "é🐱", "!a!", "a b", "a\"b", "a\\b",
        ] {
            for persisted in [false, true] {
                let input = format!("https://u:{password}@host.invalid copied {password}");
                let args = vec![
                    "claim".to_owned(),
                    "sample-own".to_owned(),
                    "--message".to_owned(),
                    input.clone(),
                    "safe".to_owned(),
                ];
                let mut value = json!({"detail":input,"recovery":{"normalized_args":args,"attempted_command":"placeholder"}});
                redact(&mut value, if persisted { &[] } else { &args });
                let expected = "https://[redacted]@host.invalid copied [redacted]";
                assert_eq!(value["detail"], expected);
                assert_eq!(value["recovery"]["normalized_args"][3], expected);
                assert_eq!(value["recovery"]["normalized_args"][4], "safe");
                assert_eq!(
                    value["recovery"]["attempted_command"],
                    crate::render_pm_command(&[
                        "claim".to_owned(),
                        "sample-own".to_owned(),
                        "--message".to_owned(),
                        expected.to_owned(),
                        "safe".to_owned()
                    ])
                );
                assert_eq!(
                    diagnostic(&format!("copied {password}; safe"), &args),
                    "copied [redacted]; safe"
                );
            }
        }
        let mut public = json!({"detail":"abc","recovery":{"normalized_args":["abc"],"attempted_command":"pm abc"}});
        let original = public.clone();
        redact(&mut public, &["abc".to_owned()]);
        assert_eq!(public, original);
        let mut identifiers = json!({"detail":"abc _abc abc_ αabc abcα abcde"});
        redact(&mut identifiers, &["https://u:abc@host.invalid".to_owned()]);
        assert_eq!(
            identifiers["detail"],
            "[redacted] _abc abc_ αabc abcα abcde"
        );
    }

    /// Non-secret URL, email and plain tokens retain exact receipts and safe retry advice.
    #[test]
    fn ordinary_invocations_preserve_refusals() {
        for token in [
            "plain",
            "user@example.invalid",
            "https://example.invalid/path",
            "user@host in prose",
            "Contact: user@example.invalid",
            "https://host/path@ref",
            "https://host?ref=user@example.invalid",
            "https://host#user@example.invalid",
            "Visit https://localhost and contact user@example.invalid",
            "urn:public-record",
            "https://@example.invalid",
        ] {
            let mut payload = json!({"code":"lock_conflict","recovery":{"normalized_args":[token],"suggested_retry":"pm claim item","suggested_retry_args":["claim","item"]}});
            let original = payload.clone();
            redact(&mut payload, &[token.to_owned()]);
            assert_eq!(payload, original);
        }
    }

    /// Separators before nested password schemes never expose the unresolved outer userinfo.
    #[test]
    fn round8_separated_nested_password_schemes() {
        for separator in [",", ";", " ", "\t", "\n", "\u{a0}"] {
            for prefix in ["secret", "secret/part"] {
                let password = format!("{prefix}{separator}value://tail");
                let input = format!("https://user:{password}@host.invalid");
                let mut value = json!({"title":input,"detail":input,"details":{input.clone():password},"examples":[input],"recovery":{"normalized_args":["--message",input],"suggested_retry":"unsafe"}});
                redact(&mut value, std::slice::from_ref(&input));
                let expected = "https://[redacted]@host.invalid";
                assert_eq!(value["title"], expected);
                assert_eq!(value["detail"], expected);
                assert_eq!(value["examples"][0], expected);
                assert_eq!(value["recovery"]["normalized_args"][1], expected);
                assert_eq!(value["details"][expected], REDACTED);
                assert!(value["recovery"].get("suggested_retry").is_none());
                assert_eq!(diagnostic(&input, std::slice::from_ref(&input)), expected);
                assert!(!crate::stringify_json(&value, false).contains("secret"));
            }
        }
    }

    /// Separate public authorities, ports and scoped paths stay intact in every refusal copy.
    #[test]
    fn round8_separate_public_urls_remain_intact() {
        for separator in [",", ";", " "] {
            for first in [
                "https://public.invalid:443/p",
                "https://public.invalid:443",
                "https://[::1]/p",
                "https://[::1]:443/p",
            ] {
                for second in [
                    "https://second.invalid/path",
                    "https://www.npmjs.com/package/@scope/x",
                ] {
                    let input = format!("{first}{separator}{second}");
                    let mut value = json!({"detail":input,"recovery":{"normalized_args":[input]}});
                    let expected = value.clone();
                    redact(&mut value, std::slice::from_ref(&input));
                    assert_eq!(value, expected);
                }
                let input =
                    format!("{first}{separator}https://other:another-secret@second.invalid/p");
                let expected = format!("{first}{separator}https://[redacted]@second.invalid/p");
                let mut value = json!({"detail":input,"recovery":{"normalized_args":[input]}});
                redact(&mut value, std::slice::from_ref(&input));
                assert_eq!(value["detail"], expected);
                assert_eq!(value["recovery"]["normalized_args"][0], expected);
            }
        }
    }

    /// Unresolved non-port authorities remain private across every public-boundary decision.
    #[test]
    fn round8_unresolved_authority_corpus() {
        for userinfo in [
            ":secret",
            "user:",
            "user:65536",
            "user?hint:secret",
            "[user:secret]",
        ] {
            let input = format!("https://{userinfo},value://tail@host.invalid");
            let mut value = json!({"detail":input});
            redact(&mut value, &[]);
            assert_eq!(value["detail"], "https://[redacted]@host.invalid");
        }
    }

    /// Registered fragments redact nested producer keys, collisions and escaped echoes.
    #[test]
    fn credential_projection_preserves_schema_and_withholds_retry() {
        let mut payload = json!({"code":"https://fixture:test-password@example.invalid","detail":"TEST-PASSWORD","details":{"https://fixture:test-password@example.invalid":"test-password","https://other:another-public-value@example.invalid":"another-public-value"},"recovery":{"normalized_args":["--message=https://fixture:test-password@example.invalid"],"suggested_retry":"unsafe","suggested_retry_args":["unsafe"],"diagnostic_class":"test-password"}});
        redact(
            &mut payload,
            &["https://fixture:test-password@example.invalid".to_owned()],
        );
        assert_eq!(payload["detail"], REDACTED);
        assert_eq!(
            payload["code"],
            "https://fixture:test-password@example.invalid"
        );
        assert_eq!(payload["recovery"]["diagnostic_class"], "test-password");
        assert_eq!(
            payload["details"]["https://[redacted]@example.invalid"],
            REDACTED
        );
        assert_eq!(
            payload["details"]["https://[redacted]@example.invalid (2)"],
            REDACTED
        );
        assert!(payload["recovery"].get("suggested_retry").is_none());
        assert!(payload["recovery"].get("suggested_retry_args").is_none());
        assert_eq!(payload["next_steps"], json!([RESTORE]));
        let original = payload.clone();
        redact(
            &mut payload,
            &["https://fixture:test-password@example.invalid".to_owned()],
        );
        assert_eq!(payload, original);
    }

    /// Persisted credentials enroll the whole whitespace-bearing userinfo before any rendering.
    #[test]
    fn persisted_credentials_redact_every_refusal_copy() {
        for secret in [
            "stored password",
            "a b",
            "abc\tdef",
            "abc\ndef",
            "a\\b\" c$d`ef",
        ] {
            let holder = format!("https://fixture:{secret}@example.invalid");
            let mut payload = json!({"claimed_by":holder,"title":format!("Owned by {holder}"),"detail":format!("Item is assigned to {holder}. Retry."),"examples":[holder],"details":{holder.clone():holder},"recovery":{"suggested_retry":"pm claim sample --force","suggested_retry_args":["claim","sample","--force"]}});
            redact(
                &mut payload,
                &[
                    "claim".to_owned(),
                    "sample".to_owned(),
                    "--author".to_owned(),
                    "beta".to_owned(),
                ],
            );
            assert_eq!(payload["claimed_by"], "https://[redacted]@example.invalid");
            assert!(!crate::stringify_json(&payload, false).contains(
                &crate::stringify_json(&json!(secret), false)
                    [1..crate::stringify_json(&json!(secret), false).len() - 1]
            ));
            assert_eq!(
                payload["title"],
                "Owned by https://[redacted]@example.invalid"
            );
            assert_eq!(
                payload["detail"],
                "Item is assigned to https://[redacted]@example.invalid. Retry."
            );
            assert!(payload["recovery"].get("suggested_retry").is_none());
        }
    }

    /// Shared public hostname suffixes survive projection of a whole-value legacy identity.
    #[test]
    fn legacy_prose_holder_preserves_the_public_hostname() {
        let raw = "https://host.invalid or user@example.invalid";
        let safe = "https://[redacted]@example.invalid";
        let (detail, context) = sdk_fields(
            safe.to_owned(),
            json!({"claimed_by":safe,"details":{"copy":"host.invalid or user"}}),
            Some(raw),
        );
        assert_eq!(detail, safe);
        assert_eq!(context["claimed_by"], safe);
        assert_eq!(context["details"]["copy"], REDACTED);
    }

    /// Whitespace-only userinfo remains private when persisted without a password separator.
    #[test]
    fn persisted_whitespace_username_is_redacted() {
        let holder = "https://stored user@example.invalid";
        let mut payload = json!({"claimed_by":holder,"detail":format!("Assigned to {holder}")});
        redact(&mut payload, &["claim".to_owned(), "sample".to_owned()]);
        assert_eq!(payload["claimed_by"], "https://[redacted]@example.invalid");
        assert!(!payload.to_string().contains("stored user"));
    }

    /// Every authority in one field is private, including later whitespace and slash passwords.
    #[test]
    fn multiple_url_credentials_are_redacted_globally() {
        for (input, expected) in [
            (
                "https://first:alpha-secret@one.invalid/p https://second:beta-secret@two.invalid/q",
                "https://[redacted]@one.invalid/p https://[redacted]@two.invalid/q",
            ),
            (
                "https://first:alpha-secret@one.invalid/p,https://second:beta-secret@two.invalid/q",
                "https://[redacted]@one.invalid/p,https://[redacted]@two.invalid/q",
            ),
            (
                "https://first:alpha-secret@one.invalid;https://second:beta-secret@two.invalid",
                "https://[redacted]@one.invalid;https://[redacted]@two.invalid",
            ),
            (
                "https://www.npmjs.com/package/@scope/x https://u:p@host",
                "https://www.npmjs.com/package/@scope/x https://[redacted]@host",
            ),
            (
                "See https://public.invalid/docs and https://fixture:abc def@example.invalid",
                "See https://public.invalid/docs and https://[redacted]@example.invalid",
            ),
            (
                "https://user:abc/def+gh==@host/x https://ghp_fixture@github.com/o/r",
                "https://[redacted]@host/x https://[redacted]@github.com/o/r",
            ),
            (
                "https://user:long-lived-secret://tail@host.invalid",
                "https://[redacted]@host.invalid",
            ),
            (
                "https://user:part://middle://tail@host.invalid;https://other:safe-secret@two.invalid",
                "https://[redacted]@host.invalid;https://[redacted]@two.invalid",
            ),
            ("https://user:pa:ss@host", "https://[redacted]@host"),
            (
                ".https://u:first-secret@one.invalid;.https://v:second-secret@two.invalid",
                ".https://[redacted]@one.invalid;.https://[redacted]@two.invalid",
            ),
            ("https://user?hint:abc@host", "https://[redacted]@host"),
        ] {
            let raw = vec![
                "claim".to_owned(),
                "sample".to_owned(),
                "--message".to_owned(),
                input.to_owned(),
            ];
            let mut payload = json!({"title":input,"detail":input,"why":input,"required":input,"examples":[input],"next_steps":[input],"claimed_by":input,"details":{input:input},"recovery":{"normalized_args":raw,"attempted_command":crate::render_pm_command(&raw),"suggested_retry":"pm claim sample"}});
            redact(&mut payload, &raw);
            for key in ["title", "detail", "why", "required", "claimed_by"] {
                assert_eq!(payload[key], expected, "{key}: {input}");
            }
            assert_eq!(payload["next_steps"][0], RESTORE);
            assert_eq!(payload["next_steps"][1], expected);
            assert_eq!(payload["examples"][0], expected);
            assert_eq!(payload["recovery"]["normalized_args"][3], expected);
            assert_eq!(payload["details"][expected], expected);
            assert!(payload["recovery"].get("suggested_retry").is_none());
            assert_eq!(redact_token(input), expected);
        }
        let raw = vec![
            "https://u:first-secret@one.invalid,https://v:second-secret@two.invalid".to_owned(),
        ];
        let mut copies = json!({"title":"first-secret second-secret","detail":"SECOND-SECRET","details":{"echo":"second-secret"}});
        redact(&mut copies, &raw);
        assert_eq!(copies["title"], "[redacted] [redacted]");
        assert_eq!(copies["detail"], "[redacted]");
        assert_eq!(copies["details"]["echo"], "[redacted]");
        let mut copies =
            json!({"title":"long-lived-secret://tail", "detail":"LONG-LIVED-SECRET://TAIL"});
        redact(
            &mut copies,
            &["https://user:long-lived-secret://tail@host.invalid".to_owned()],
        );
        assert_eq!(copies["title"], "[redacted]");
        assert_eq!(copies["detail"], "[redacted]");
        let public = "https://www.npmjs.com/package/@scope/x";
        let original = json!({"detail":public,"recovery":{"suggested_retry":public}});
        let mut payload = original.clone();
        redact(&mut payload, &[public.to_owned()]);
        assert_eq!(payload, original);
    }

    /// Replay examples are rebuilt from projected arguments, without retaining copied credentials.
    #[test]
    fn round5_refusal_rebuild_and_field_order_corpus() {
        let raw = vec![
            "claim".to_owned(),
            "https://u:long-secret@host.invalid".to_owned(),
        ];
        let command = crate::render_pm_command(&raw);
        for exit in [false, true] {
            let mut payload = json!({"title":"Refused","examples":[command,"independent"],"recovery":{"normalized_args":raw,"attempted_command":command,"suggested_retry":"retry","suggested_retry_args":["retry"]}});
            if exit {
                payload["exit_code"] = json!(4);
            }
            redact(&mut payload, &raw);
            assert_eq!(
                payload["examples"][0],
                payload["recovery"]["attempted_command"]
            );
            assert_eq!(payload["examples"][1], "independent");
            assert_eq!(payload["next_steps"][0], RESTORE);
            assert!(!payload.to_string().contains("long-secret"));
        }
        let mut payload = json!({"next_steps":[RESTORE,"Keep this"],"recovery":null});
        redact(&mut payload, &raw);
        assert_eq!(payload["next_steps"], json!([RESTORE, "Keep this"]));
        assert!(url_schemes("123://host").is_empty());
        let mut payload = json!({"detail":"https://u:long-secret@host.invalid","recovery":{"attempted_command":"echo"}});
        redact(&mut payload, &[]);
        assert!(!payload.to_string().contains("long-secret"));
    }

    /// Escaped separators, short fragments beside large passwords and nested metadata stay safe.
    #[test]
    fn round5_credential_boundary_corpus() {
        for public in [
            "https://host.invalid:443/path",
            "See https://host.invalid and user@example.invalid",
            "https://@host.invalid",
        ] {
            assert_eq!(diagnostic(public, &[]), public);
        }
        assert_eq!(
            redact_token("arg=https://stored user@host.invalid"),
            "arg=https://[redacted]@host.invalid"
        );
        assert_eq!(
            redact_token("https:\\\\u:secret@host.invalid"),
            "https:\\\\[redacted]@host.invalid"
        );
        let credentials = Credentials::new(
            &[
                format!("https://u:{}@host.invalid", "large".repeat(100_000)),
                "https://v:small6@other.invalid".to_owned(),
            ],
            None,
        );
        assert_eq!(credentials.text("small6", false), REDACTED);
        assert_eq!(credentials.text("ordinary", false), "ordinary");
        let mut payload = json!({"code":4,"details":{"normalizedInvocationArgs":[{"echo":"https://u:long-secret@host.invalid"}]}});
        redact(&mut payload, &[]);
        assert_eq!(payload["code"], 4);
        assert_eq!(
            payload["details"]["normalizedInvocationArgs"][0]["echo"],
            "https://[redacted]@host.invalid"
        );
        let raw = vec!["https://u:long-secret@host.invalid".to_owned()];
        let mut payload = json!({"recovery":{"normalized_args":raw,"attempted_command":"retry"}});
        redact(&mut payload, &raw);
        assert_eq!(payload["examples"], Value::Null);
        assert!(!payload.to_string().contains("long-secret"));
    }

    /// Persisted blocker titles register copied secrets even when the invocation has no credentials.
    #[test]
    fn round5_stored_blocker_title_registers_copied_credentials() {
        let title =
            "https://user:long-lived-secret://tail@host.invalid copied long-lived-secret://tail";
        let mut payload = json!({"code":"start_blocked_by_open_dependency","detail":"The blocker is open","details":{"open_blockers":[{"id":"gate","title":title}]},"next_steps":["Inspect long-lived-secret://tail"],"recovery":{"suggested_retry":"pm next"}});
        redact(&mut payload, &["claim".to_owned(), "sample".to_owned()]);
        assert_eq!(
            payload["details"]["open_blockers"][0]["title"],
            "https://[redacted]@host.invalid copied [redacted]"
        );
        assert!(!payload.to_string().contains("long-lived-secret"));
        assert_eq!(payload["next_steps"][1], "Inspect [redacted]");
        assert!(payload["recovery"].get("suggested_retry").is_none());
    }

    /// The public projection preserves JSON shapes and masks nested values.
    #[test]
    fn redact_preserves_non_object_payloads() {
        let url = "https://fixture:synthetic-secret@example.invalid";
        let safe = "https://[redacted]@example.invalid";
        let mut array = json!([url, {"value":"synthetic-secret"}]);
        redact(&mut array, &[]);
        assert_eq!(array, json!([safe, {"value":REDACTED}]));
        let mut scalar = json!(url);
        redact(&mut scalar, &[]);
        assert_eq!(scalar, safe);
        let mut null = Value::Null;
        redact(&mut null, &[url.to_owned()]);
        assert_eq!(null, Value::Null);
    }

    /// Holder-only projection warns when a displayed next step loses its operand.
    #[test]
    fn stored_holder_projection_warns_when_next_step_changes() {
        for (operand, changed) in [("sample-own", false), ("synthetic-secret", true)] {
            let mut payload = json!({
                "code":"already_claimed_by",
                "claimed_by":"https://fixture:synthetic-secret@example.invalid",
                "recovery":{"normalized_args":["claim","sample-own"]},
                "next_steps":[format!("pm get {operand}")]
            });
            redact(&mut payload, &["claim".into(), "sample-own".into()]);
            assert_eq!(payload["claimed_by"], "https://[redacted]@example.invalid");
            if changed {
                assert_eq!(
                    payload["next_steps"],
                    json!([RESTORE, crate::render_pm_command(["get", REDACTED])])
                );
            } else {
                assert_eq!(payload["next_steps"], json!(["pm get sample-own"]));
            }
        }
    }

    /// Stored identities protect copied values without ambient CLI enrollment.
    #[test]
    fn redact_registers_custom_holder_without_cli_scope() {
        for separator in ["@", "%40"] {
            let holder = format!("custom:author:synthetic-secret{separator}example.invalid");
            let mut payload = json!({
                "code":"already_claimed_by",
                "claimed_by":holder,
                "title":format!("Held by {holder}"),
                "detail":format!("Held by {holder}"),
                "recovery":{
                    "normalized_args":["claim","sample","--author","beta","--message=synthetic-secret"],
                    "provided_fields":["--author"],
                    "attempted_command":"pm claim sample --author beta --message=synthetic-secret",
                    "copy":"synthetic-secret",
                    "suggested_retry":"pm claim sample",
                    "suggested_retry_args":["claim","sample"]
                }
            });
            redact(&mut payload, &[]);
            assert_eq!(
                payload["claimed_by"],
                format!("custom:[redacted]{separator}example.invalid")
            );
            assert_eq!(payload["recovery"]["copy"], REDACTED);
            assert_eq!(payload["recovery"]["normalized_args"][2], "--author");
            assert_eq!(
                payload["recovery"]["normalized_args"][4],
                "--message=[redacted]"
            );
            assert_eq!(payload["recovery"]["provided_fields"], json!(["--author"]));
            assert!(
                payload["recovery"]["attempted_command"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("--author beta")
            );
            assert!(payload["recovery"].get("suggested_retry").is_none());
            assert!(payload["recovery"].get("suggested_retry_args").is_none());
            assert!(!payload.to_string().contains("synthetic-secret"));
        }
    }

    /// UTF-16 fragments and shell/JSON spellings are projected without shifting boundaries.
    #[test]
    fn unicode_and_escaped_fragments_are_redacted() {
        for secret in ["ab🚀cdefgh", "a\\b\"c$d`efgh", "a b", "İabcdef"] {
            let credentials =
                Credentials::new(&[format!("https://fixture:{secret}@example.invalid")], None);
            let encoded = crate::stringify_json(&json!(secret), false);
            assert_eq!(credentials.text(secret, false), REDACTED);
            assert_eq!(
                credentials.text(&encoded[1..encoded.len() - 1], false),
                REDACTED
            );
            assert_eq!(credentials.text(&windows_spelling(secret), false), REDACTED);
        }
        assert_eq!(
            lower("İabcdef"),
            "İabcdef".encode_utf16().collect::<Vec<_>>()
        );
    }
}

#[cfg(test)]
mod stored_diagnostics {
    use super::*;
    /// Duplicate, parse, lock and history text all use the same pre-projection registry.
    #[test]
    fn round15_stored_diagnostic_credentials() {
        for prefix in [
            "duplicate id",
            "invalid document",
            "lock owner",
            "invalid history",
        ] {
            for (source, secret) in corpus::DIAGNOSTICS {
                let text = format!("{prefix}: {source}");
                let actual = diagnostic(&text, &["deps".to_owned(), "sample-own".to_owned()]);
                assert!(
                    !actual.contains(secret),
                    "copied credential must be redacted"
                );
                assert!(actual.contains(REDACTED));
            }
            for source in corpus::PUBLIC_DIAGNOSTICS {
                let text = format!("{prefix}: {source}");
                assert_eq!(diagnostic(&text, &[]), text);
            }
        }
    }
}

#[cfg(test)]
#[path = "../tests/support/refusal_unit.rs"]
mod coverage_regressions;
