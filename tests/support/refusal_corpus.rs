//! Shared bare/decorated authority cases for registration, redaction and process refusals.

/// Input and emitted URL text; equality denotes a public value with safe retry advice.
pub const AUTHORITIES: &[(&str, &str)] = &[
    (
        "https://stored and private-token@host.invalid",
        "https://[redacted]@host.invalid",
    ),
    (
        "https://stored user@host.invalid",
        "https://[redacted]@host.invalid",
    ),
    (
        "https://user:private-token@host.invalid",
        "https://[redacted]@host.invalid",
    ),
    (
        "https://host.invalid or user@example.invalid",
        "https://host.invalid or user@example.invalid",
    ),
    (
        "https://host.invalid and user@example.invalid",
        "https://host.invalid and user@example.invalid",
    ),
    (
        "https://host.invalid/path user@example.invalid",
        "https://host.invalid/path user@example.invalid",
    ),
    (
        "https://host.invalid?ref=user@example.invalid",
        "https://host.invalid?ref=user@example.invalid",
    ),
    (
        "https://host.invalid#user@example.invalid",
        "https://host.invalid#user@example.invalid",
    ),
    (
        "https://host.invalid/path@ref",
        "https://host.invalid/path@ref",
    ),
    (
        "https://intranet pass@host.invalid",
        "https://[redacted]@host.invalid",
    ),
    (
        "https://u:p@host.invalid",
        "https://[redacted]@host.invalid",
    ),
    (
        "https://127.0.0.1:8080 then ops@example.invalid",
        "https://127.0.0.1:8080 then ops@example.invalid",
    ),
    (
        "https://[::1] and admin@example.invalid",
        "https://[::1] and admin@example.invalid",
    ),
    (
        "https://[::1]:8080 then ops@example.invalid",
        "https://[::1]:8080 then ops@example.invalid",
    ),
    (
        "https://localhost or ops@example.invalid",
        "https://localhost or ops@example.invalid",
    ),
    (
        "https://localhost:8080 then ops@example.invalid",
        "https://localhost:8080 then ops@example.invalid",
    ),
    (
        "https://stored.name user@host.invalid",
        "https://stored.name user@host.invalid",
    ),
    (
        "https://stored.name user name@host.invalid",
        "https://stored.name user name@host.invalid",
    ),
    (
        "https:// host@host.invalid",
        "https://[redacted]@host.invalid",
    ),
    (
        "https://bad..label pass@host.invalid",
        "https://[redacted]@host.invalid",
    ),
    (
        "https://localhost:bad pass@host.invalid",
        "https://[redacted]@host.invalid",
    ),
    (
        "https://[bad] pass@host.invalid",
        "https://[redacted]@host.invalid",
    ),
    (
        "https://[::1]junk pass@host.invalid",
        "https://[redacted]@host.invalid",
    ),
    (
        "https://localhost: pass@host.invalid",
        "https://[redacted]@host.invalid",
    ),
    (
        "https://localhost:65536 pass@host.invalid",
        "https://[redacted]@host.invalid",
    ),
    (
        "https://[bad pass@host.invalid",
        "https://[redacted]@host.invalid",
    ),
    (
        "https://LOCALHOST:80 then ops@example.invalid",
        "https://LOCALHOST:80 then ops@example.invalid",
    ),
    (
        "https://127.0.0.1:8080/path then ops@example.invalid",
        "https://127.0.0.1:8080/path then ops@example.invalid",
    ),
    (
        "https://host.invalid:8080?ref=x then ops@example.invalid",
        "https://host.invalid:8080?ref=x then ops@example.invalid",
    ),
    (
        "https://localhost@host.invalid then text",
        "https://[redacted]@host.invalid then text",
    ),
    (
        "https://bad.name:secret:2 pass@host.invalid",
        "https://[redacted]@host.invalid",
    ),
    (
        "https://bad!.name pass@host.invalid",
        "https://[redacted]@host.invalid",
    ),
    (
        "https://-bad.name pass@host.invalid",
        "https://[redacted]@host.invalid",
    ),
    (
        "https://bad-.name pass@host.invalid",
        "https://[redacted]@host.invalid",
    ),
    (
        "https://host.invalid. then ops@example.invalid",
        "https://host.invalid. then ops@example.invalid",
    ),
    (
        "https://host-name.invalid then ops@example.invalid",
        "https://host-name.invalid then ops@example.invalid",
    ),
    (
        "https://bad!x.name pass@host.invalid",
        "https://[redacted]@host.invalid",
    ),
    ("user@example.invalid", "user@example.invalid"),
];

/// Identical URL boundaries apply regardless of surrounding producer decoration.
pub const DECORATIONS: &[&str] = &["", "Gate: ", "Contact "];

/// Copied slash-bearing passwords must also be projected outside the URL.
pub const COPIED_PASSWORDS: &[(&str, &str)] = &[
    (
        "https://user.invalid:443/secret@host.invalid copied 443/secret",
        "https://[redacted]@host.invalid copied [redacted]",
    ),
    (
        "Message: \"https://user.invalid:443/secret@host.invalid copied 443/secret\"",
        "Message: \"https://[redacted]@host.invalid copied [redacted]\"",
    ),
];

/// Stored diagnostics enroll URL credentials before projecting copies elsewhere in the text.
pub const DIAGNOSTICS: &[(&str, &str)] = &[
    (
        "https://u:demo-secret@host.invalid copied demo-secret",
        "demo-secret",
    ),
    ("https://u:abc@host.invalid copied abc", "abc"),
    (
        "https://stored user@host.invalid copied stored user",
        "stored user",
    ),
    (
        "https://user.invalid:443/secret@host.invalid copied 443/secret",
        "443/secret",
    ),
    (
        "https://public.invalid/path@ref https://u:demo-secret@host.invalid copied demo-secret",
        "demo-secret",
    ),
];
/// Public diagnostic data must remain verbatim when it enrolls no secret.
pub const PUBLIC_DIAGNOSTICS: &[&str] = &[
    "Contact https://host.invalid or user@example.invalid",
    "https://public.invalid/path@ref copied demo-secret",
    "https://127.0.0.1:8080 then ops@example.invalid",
];

/// Username and password copies share registration, including short whole-token controls.
pub const USERINFO_COMPONENTS: &[(&str, &str, &str)] = &[
    (
        "https://demo-user-token:x@host.invalid",
        "demo-user-token x github legit",
        "[redacted] [redacted] github legit",
    ),
    (
        "https://demo-user-token@host.invalid",
        "demo-user-token github legit",
        "[redacted] github legit",
    ),
    (
        "https://demo-user-token:@host.invalid",
        "demo-user-token github legit",
        "[redacted] github legit",
    ),
    (
        "https://git:x@host.invalid",
        "git x github legit",
        "[redacted] [redacted] github legit",
    ),
    (
        "https://u:x@host.invalid",
        "u x github legit",
        "[redacted] [redacted] github legit",
    ),
    (
        "https://:demo-password@host.invalid",
        "demo-password github legit",
        "[redacted] github legit",
    ),
    (
        "https://user.invalid:x@host.invalid",
        "user.invalid x github legit",
        "[redacted] [redacted] github legit",
    ),
    (
        "https://user.invalid@host.invalid",
        "user.invalid github legit",
        "[redacted] github legit",
    ),
    (
        "https://user.invalid:@host.invalid",
        "user.invalid github legit",
        "[redacted] github legit",
    ),
    ("https://:@host.invalid", "github legit", "github legit"),
];

/// Separate URLs and nested schemes share the same field and recovery boundaries.
pub const NEIGHBORING_URLS: &[(&str, &str)] = &[
    (
        "https://host.invalid:443/ x https://u2:secret2@two.invalid",
        "https://host.invalid:443/ x https://[redacted]@two.invalid",
    ),
    (
        "https://intranet:443 then https://u2:pa:ss@two.invalid",
        "https://intranet:443 then https://[redacted]@two.invalid",
    ),
    (
        "https://intranet:443 then https://two.invalid/path@ref",
        "https://intranet:443 then https://two.invalid/path@ref",
    ),
    (
        r#""https://host.invalid:443","https://u2:pass://tail@two.invalid""#,
        r#""https://host.invalid:443","https://[redacted]@two.invalid""#,
    ),
    (
        "https://host.invalid?time=12:30;https://u2:secret2@two.invalid",
        "https://host.invalid?time=12:30;https://[redacted]@two.invalid",
    ),
    ("https://u:pa:ss@h", "https://[redacted]@h"),
    ("https://u:pass://tail@h", "https://[redacted]@h"),
    ("https://u:pass nested://tail@h", "https://[redacted]@h"),
    (
        "https://u:443 words nested://tail@h",
        "https://[redacted]@h",
    ),
    ("https://u:443,part,nested://tail@h", "https://[redacted]@h"),
    (
        "https://user.invalid,alias:pass,nested://u:tail@h",
        "https://[redacted]@h",
    ),
    (
        "https://u:pa:123,nested://tail@host.invalid",
        "https://[redacted]@host.invalid",
    ),
    (
        "'https://host.invalid:443';'https://token@two.invalid'",
        "'https://host.invalid:443';'https://[redacted]@two.invalid'",
    ),
    (
        "'https://host.invalid:443',https://u:pass@two.invalid",
        "'https://host.invalid:443',https://[redacted]@two.invalid",
    ),
    (
        "https://u:unresolved,nested://tail",
        "https://u:unresolved,nested://tail",
    ),
    (
        "https://alice:443 words nested://bob:tail@h",
        "https://[redacted]@h",
    ),
    (
        "https://alice:443 words nested://bob:tail@two.invalid",
        "https://[redacted]@two.invalid",
    ),
    (
        "https://intranet:443 then https://token@two.invalid",
        "https://intranet:443 then https://[redacted]@two.invalid",
    ),
    (
        "https://intranet:443 then FTP://u:pass://tail@two.invalid",
        "https://intranet:443 then FTP://[redacted]@two.invalid",
    ),
    (
        "https://alice:443/part words nested://bob:tail@two.invalid",
        "https://[redacted]@two.invalid",
    ),
    (
        "https://host.invalid:443/path;custom://token@h",
        "https://host.invalid:443/path;custom://[redacted]@h",
    ),
    (
        "https://alice:443 words wss://bob:tail@h",
        "https://[redacted]@h",
    ),
    (
        "https://bad..label:443 then wss://bob:tail@two.invalid",
        "https://[redacted]@two.invalid",
    ),
    (
        "https://public.invalid.:443 then https://token@two.invalid",
        "https://public.invalid.:443 then https://[redacted]@two.invalid",
    ),
    (
        "https://intranet:443 then https://bare",
        "https://intranet:443 then https://bare",
    ),
    (
        "https://intranet:443 then https://o'connor,dev;team@two.invalid",
        "https://intranet:443 then https://[redacted]@two.invalid",
    ),
    (
        "https://intranet:443 then https://token@two.invalid,https://third.invalid/path",
        "https://intranet:443 then https://[redacted]@two.invalid,https://third.invalid/path",
    ),
    (
        "https://intranet:443 https://user:secret@h",
        "https://intranet:443 https://[redacted]@h",
    ),
    (
        "https://intranet:443;http://token@service:8080/p",
        "https://intranet:443;http://[redacted]@service:8080/p",
    ),
    (
        "https://intranet:443/path,ws://h/path@ref",
        "https://intranet:443/path,ws://h/path@ref",
    ),
    ("https://u:443 nested://bob:tail@h", "https://[redacted]@h"),
    (
        "https://u:443 ftp://bob:tail@bad..label",
        "https://[redacted]@bad..label",
    ),
    (
        "https://intranet words wss://token@h",
        "https://intranet words wss://[redacted]@h",
    ),
    (
        "https://alice:443 words wss://[bad]/ref@two.invalid",
        "https://[redacted]@two.invalid",
    ),
    (
        "https://alice:443 words wss:///ref@two.invalid",
        "https://[redacted]@two.invalid",
    ),
    (
        "https://alice:443 words wss://@two.invalid",
        "https://[redacted]@two.invalid",
    ),
    ("wss://@two.invalid", "wss://@two.invalid"),
    (
        "https://alice:443 words ftp://[bad]?ref@two.invalid",
        "https://[redacted]@two.invalid",
    ),
    (
        "https://alice:443 words ftp://[bad]#ref@two.invalid",
        "https://[redacted]@two.invalid",
    ),
    (
        "https://alice:443','nested://tail@two.invalid",
        "https://[redacted]@two.invalid",
    ),
    (
        r#"https://alice:443","nested://tail@two.invalid"#,
        "https://[redacted]@two.invalid",
    ),
    (
        "'https://host.invalid:443';'custom://token@two.invalid'",
        "'https://host.invalid:443';'custom://[redacted]@two.invalid'",
    ),
    (
        "https://intranet:443 https://user:two words@two.invalid",
        "https://intranet:443 https://[redacted]@two.invalid",
    ),
    (
        "https://intranet:443;ftp://user:two\u{a0}words@service:8080/p",
        "https://intranet:443;ftp://[redacted]@service:8080/p",
    ),
    (
        "https://intranet:443 then https://token@two.invalid, https://third.invalid/path",
        "https://intranet:443 then https://[redacted]@two.invalid, https://third.invalid/path",
    ),
    (
        "https://intranet:443 then https://user:two words@two.invalid; https://third.invalid",
        "https://intranet:443 then https://[redacted]@two.invalid; https://third.invalid",
    ),
    (
        "https://intranet:443 then https://user:alpha,beta;gamma@two.invalid, contact ops@example.invalid; https://third.invalid/path",
        "https://intranet:443 then https://[redacted]@two.invalid, contact ops@example.invalid; https://third.invalid/path",
    ),
    (
        "https://intranet:443 then https://token@two.invalid; contact ops@example.invalid, https://third.invalid/path",
        "https://intranet:443 then https://[redacted]@two.invalid; contact ops@example.invalid, https://third.invalid/path",
    ),
    (
        "https://intranet:443 then https://user:two/words@two.invalid/path",
        "https://intranet:443 then https://[redacted]@two.invalid/path",
    ),
    (
        "https://alice:443 words wss://[bad:1]/ref@two.invalid",
        "https://[redacted]@two.invalid",
    ),
    (
        "https://alice:443 words wss://bad:bad/path?ref@two.invalid",
        "https://[redacted]@two.invalid",
    ),
    (
        "https://alice:443 words wss://bad:bad?ref@two.invalid",
        "https://[redacted]@two.invalid",
    ),
    (
        "https://alice:443 words ftp://unresolved person@two.invalid",
        "https://[redacted]@two.invalid",
    ),
    (
        r#"\"https://host.invalid:443\";\"custom://token@two.invalid\""#,
        r#"\"https://host.invalid:443\";\"custom://[redacted]@two.invalid\""#,
    ),
    (
        r"https://intranet:443 wss:\\user:two words@two.invalid",
        r"https://intranet:443 wss:\\[redacted]@two.invalid",
    ),
    (
        "'https://intranet:443 then';'https://token@two.invalid'",
        "'https://intranet:443 then';'https://[redacted]@two.invalid'",
    ),
    (
        "https://intranet:443 then wss://bad:port/path",
        "https://intranet:443 then wss://bad:port/path",
    ),
    (
        "ftp://first:private@one.invalid https://alice:443 words wss://[bad]/ref@two.invalid",
        "ftp://[redacted]@one.invalid https://[redacted]@two.invalid",
    ),
    (
        "https://user:fictional-key%40one.invalid,https://token@two.invalid",
        "https://[redacted]%40one.invalid,https://[redacted]@two.invalid",
    ),
    (
        "https://u:prefix%40sensitive-secret://tail@host.invalid",
        "https://[redacted]@host.invalid",
    ),
    (
        r"https://u:prefix%40sens:\\tail@host.invalid",
        "https://[redacted]@host.invalid",
    ),
    (
        "https://u:prefix%40sensitive nested:\\tail@h",
        "https://[redacted]@h",
    ),
    (
        "https://u:prefix%40sensitive nested://tail@h",
        "https://[redacted]@h",
    ),
    (
        "https://u:prefix%40://private nested://tail@h",
        "https://[redacted]@h",
    ),
    (
        r"https://u:prefix%40://private nested:\\tail@h",
        "https://[redacted]@h",
    ),
    (
        "https://u:prefix%40://sens://tail@h",
        "https://[redacted]@h",
    ),
    (
        "https://u:prefix%40://private/path nested://tail@h",
        "https://[redacted]@h",
    ),
    (
        "https://u:pa%40sens://tail@host.invalid,https://u2:secret2@two.invalid",
        "https://[redacted]@host.invalid,https://[redacted]@two.invalid",
    ),
    (
        "https://u:pa%40sens://tail",
        "https://[redacted]%40sens://tail",
    ),
    (
        "https://token@one.invalid https://u:pa%40sens://tail",
        "https://[redacted]@one.invalid https://[redacted]%40sens://tail",
    ),
    (
        "'https://intranet:443' then https://user name@host.invalid",
        "'https://intranet:443' then https://[redacted]@host.invalid",
    ),
    ("123://public.invalid", "123://public.invalid"),
    (
        r"https://intranet:443 wss:\\\\user:two words@two.invalid",
        r"https://intranet:443 wss:\\\\[redacted]@two.invalid",
    ),
    (
        r"https://alice:443 words wss:\\\ref@two.invalid",
        "https://[redacted]@two.invalid",
    ),
    (
        "'https://intranet:443' then https://user:secret@two.invalid",
        "'https://intranet:443' then https://[redacted]@two.invalid",
    ),
    (
        "https://intranet:443 then 'https://service:8443' then https://user:secret@two.invalid",
        "https://intranet:443 then 'https://service:8443' then https://[redacted]@two.invalid",
    ),
    (
        r#"https://intranet:443 then 'https://service:8443""#,
        r#"https://intranet:443 then 'https://service:8443""#,
    ),
    (
        r#"https://intranet:443 then \"https://two.invalid\" then https://token@three.invalid"#,
        r#"https://intranet:443 then \"https://two.invalid\" then https://[redacted]@three.invalid"#,
    ),
    (
        "https://intranet:443 then 'https://token@two.invalid'; https://three.invalid",
        "https://intranet:443 then 'https://[redacted]@two.invalid'; https://three.invalid",
    ),
    (
        r#""https://intranet:443 then https://token@two.invalid" tail"#,
        r#""https://intranet:443 then https://[redacted]@two.invalid" tail"#,
    ),
    (
        r#""https://intranet:443/path' then https://token@two.invalid" tail"#,
        r#""https://intranet:443/path' then https://[redacted]@two.invalid" tail"#,
    ),
    (
        r#""https://intranet:443" then FTP://token@two.invalid"#,
        r#""https://intranet:443" then FTP://[redacted]@two.invalid"#,
    ),
    (
        r#"\\"https://intranet:443\\" then wss://user:two words@two.invalid"#,
        r#"\\"https://intranet:443\\" then wss://[redacted]@two.invalid"#,
    ),
    (
        r#""https://alice:443' then wss://token@two.invalid"#,
        r#""https://[redacted]@two.invalid"#,
    ),
    (
        r#""https://alice:443\' then wss://token@two.invalid"#,
        r#""https://[redacted]@two.invalid"#,
    ),
    (
        r"https://intranet:443/path\' then ftp://token@two.invalid",
        r"https://intranet:443/path\' then ftp://[redacted]@two.invalid",
    ),
];

/// Public query, fragment and surrounding prose stay outside neighboring URL credentials.
pub const BOUNDED_URL_AUTHORITIES: &[(&str, &str)] = &[
    (
        "https://public.invalid?time=12:30;custom://token@h",
        "https://public.invalid?time=12:30;custom://[redacted]@h",
    ),
    (
        "https://public.invalid?time=12:30,custom://placeholder-user:placeholder-password@host.invalid",
        "https://public.invalid?time=12:30,custom://[redacted]@host.invalid",
    ),
    (
        "custom://public.invalid?time=12:30;http://placeholder-user@host.invalid",
        "custom://public.invalid?time=12:30;http://[redacted]@host.invalid",
    ),
    (
        "custom://placeholder-user@host.invalid,http://public.invalid?time=12:30",
        "custom://[redacted]@host.invalid,http://public.invalid?time=12:30",
    ),
    (
        "https://public.invalid:8443?ref=12:30@sample.invalid;custom://placeholder-user@h",
        "https://public.invalid:8443?ref=12:30@sample.invalid;custom://[redacted]@h",
    ),
    (
        "https://public.invalid?ref=12:30@sample.invalid",
        "https://public.invalid?ref=12:30@sample.invalid",
    ),
    (
        "https://public.invalid at 12:30;https://placeholder-user@host.invalid",
        "https://public.invalid at 12:30;https://[redacted]@host.invalid",
    ),
    (
        "https://public.invalid:8443/path?ref=12:30@sample.invalid",
        "https://public.invalid:8443/path?ref=12:30@sample.invalid",
    ),
    (
        r"https://public.invalid:8443\path?ref=12:30@sample.invalid;custom://placeholder-user@h",
        r"https://public.invalid:8443\path?ref=12:30@sample.invalid;custom://[redacted]@h",
    ),
    (
        r"https://placeholder.invalid:443\'?ref:placeholder@host.invalid",
        "https://[redacted]@host.invalid",
    ),
    (
        "custom://placeholder-user:placeholder%40password@host.invalid;https://public.invalid",
        "custom://[redacted]@host.invalid;https://public.invalid",
    ),
    (
        "https://placeholder-user:placeholder-password%40host.invalid;custom://public.invalid",
        "https://[redacted]%40host.invalid;custom://public.invalid",
    ),
    (
        "https://[2001:db8::1]:8443?ref=12:30@sample.invalid;custom://placeholder-user@[2001:db8::2]",
        "https://[2001:db8::1]:8443?ref=12:30@sample.invalid;custom://[redacted]@[2001:db8::2]",
    ),
    (
        "custom://public.invalid:8443#ref=12:30@sample.invalid",
        "custom://public.invalid:8443#ref=12:30@sample.invalid",
    ),
];

/// Unmatched neighboring quotes keep the entire credential private, including copied scheme text.
pub const UNMATCHED_NEIGHBOR_QUOTES: &[(&str, &str)] = &[
    (
        "https://alice:443 words https://two.invalid'/secret@h",
        "[redacted][redacted]@h",
    ),
    (
        r#"https://alice:443 words "https://two.invalid'/secret@h"#,
        "[redacted][redacted]@h",
    ),
    (
        r"https://alice:443 words https://two.invalid\'/secret@h",
        "[redacted][redacted]@h",
    ),
];

/// Completed credential hosts end before public email text and copied password echoes.
pub const EMAIL_AFTER_CREDENTIALS: &[(&str, &str)] = &[
    (
        "https://u:abc@host.invalid contact a@b.invalid copied abc",
        "https://[redacted]@host.invalid contact a@b.invalid copied [redacted]",
    ),
    (
        "https://u:abc@host.invalid and ops@example.invalid",
        "https://[redacted]@host.invalid and ops@example.invalid",
    ),
    (
        "https://u:abc@host.invalid and ops@example.invalid copied abc",
        "https://[redacted]@host.invalid and ops@example.invalid copied [redacted]",
    ),
    (
        "https://u:abc@127.0.0.1:8080 contact a@b.invalid copied abc",
        "https://[redacted]@127.0.0.1:8080 contact a@b.invalid copied [redacted]",
    ),
    (
        "https://u:abc@[::1]:8080 contact a@b.invalid copied abc",
        "https://[redacted]@[::1]:8080 contact a@b.invalid copied [redacted]",
    ),
    (
        "https://u:abc@localhost contact a@b.invalid copied abc",
        "https://[redacted]@localhost contact a@b.invalid copied [redacted]",
    ),
    (
        "https://u:abc/def@host.invalid/path contact a@b.invalid copied abc/def",
        "https://[redacted]@host.invalid/path contact a@b.invalid copied [redacted]",
    ),
    (
        "https://u:alpha beta@host.invalid contact a@b.invalid copied alpha beta",
        "https://[redacted]@host.invalid contact a@b.invalid copied [redacted]",
    ),
    (
        "https://u:abc@def@host.invalid contact a@b.invalid copied abc@def",
        "https://[redacted]@host.invalid contact a@b.invalid copied [redacted]",
    ),
    (
        "https://host.invalid contact a@b.invalid copied abc",
        "https://host.invalid contact a@b.invalid copied abc",
    ),
];
