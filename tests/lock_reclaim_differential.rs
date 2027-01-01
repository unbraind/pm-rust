//! Exercises item lock decisions through both CLIs and inspects durable effects.
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::process::Stdio;
use std::process::{Command, Output};

use serde_json::{Value, json};
use tempfile::TempDir;

#[path = "support/process_environment.rs"]
mod process_environment;
#[path = "support/published_cli.rs"]
mod published_cli;

const ID: &str = "sample-own";
const EXPIRED: &str = "2000-01-01T00:00:00.000Z";
const FRESH: &str = "2999-01-01T00:00:00.000Z";
type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Decision {
    Reclaim,
    Override,
    Keep,
}

#[derive(Clone, Copy)]
enum Status {
    Fresh,
    Expired,
    #[cfg(target_os = "linux")]
    DeadOwner,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FixtureFile {
    Regular,
    OldMtime,
    Unreadable,
    #[cfg(unix)]
    OldUnreadable,
}

struct Receipt {
    name: &'static str,
    bytes: Vec<u8>,
    status: Status,
    file: FixtureFile,
    owner_evidence: bool,
}

impl Receipt {
    fn new(name: &'static str, value: &Value, stale: bool) -> Self {
        Self::raw(name, value.to_string().into_bytes(), stale)
    }

    fn raw(name: &'static str, bytes: Vec<u8>, stale: bool) -> Self {
        Self {
            name,
            bytes,
            status: if stale {
                Status::Expired
            } else {
                Status::Fresh
            },
            file: FixtureFile::Regular,
            owner_evidence: false,
        }
    }

    fn decision(&self, override_required: bool, force: bool) -> Decision {
        #[cfg(unix)]
        if self.file == FixtureFile::OldUnreadable {
            return if force {
                Decision::Reclaim
            } else {
                Decision::Keep
            };
        }
        match self.status {
            Status::Expired if override_required && !force => Decision::Override,
            Status::Expired => Decision::Reclaim,
            #[cfg(target_os = "linux")]
            Status::DeadOwner => Decision::Reclaim,
            Status::Fresh => Decision::Keep,
        }
    }

    fn plant(&self, root: &Path, id: &str) -> TestResult<PathBuf> {
        let path = root.join(format!(".agents/pm/locks/{id}.lock"));
        let bytes = if id == ID {
            None
        } else {
            serde_json::from_slice::<Value>(&self.bytes)
                .ok()
                .map(|mut receipt| {
                    receipt["id"] = json!(id);
                    receipt.to_string().into_bytes()
                })
        };
        fs::write(&path, bytes.as_deref().unwrap_or(&self.bytes))?;
        let old_mtime = self.file == FixtureFile::OldMtime;
        #[cfg(unix)]
        let old_mtime = old_mtime || self.file == FixtureFile::OldUnreadable;
        // The time both writers give an unfinished receipt must not run out on a slow host.
        let modified = if old_mtime {
            std::time::UNIX_EPOCH
        } else {
            std::time::SystemTime::now() + std::time::Duration::from_secs(600)
        };
        fs::File::options()
            .write(true)
            .open(&path)?
            .set_modified(modified)?;
        #[cfg(unix)]
        if matches!(
            self.file,
            FixtureFile::Unreadable | FixtureFile::OldUnreadable
        ) {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o000))?;
        }
        Ok(path)
    }
}

fn lease(created: &str) -> Value {
    json!({"id":ID,"pid":0,"owner":"fixture","created_at":created,"ttl_seconds":1})
}

fn cases() -> TestResult<Vec<Receipt>> {
    let within_ttl = (time::OffsetDateTime::now_utc() - time::Duration::minutes(10))
        .format(&time::format_description::well_known::Rfc3339)?;
    let mut long_receipt = lease(EXPIRED);
    long_receipt["ttl_seconds"] = json!(4_000_000_000_u64);
    let mut missing_pid = lease(FRESH);
    missing_pid
        .as_object_mut()
        .ok_or("receipt shape")?
        .remove("pid");
    let mut bad_token = lease(FRESH);
    bad_token["token"] = json!(" ");
    let mut fresh_old_mtime = Receipt::new("fresh zero PID with old mtime", &lease(FRESH), false);
    fresh_old_mtime.file = FixtureFile::OldMtime;
    let rows = vec![
        Receipt::new("expired zero PID", &lease(EXPIRED), true),
        fresh_old_mtime,
        Receipt::new(
            "age below configured TTL but above receipt TTL",
            &lease(&within_ttl),
            false,
        ),
        Receipt::new(
            "age above configured TTL but below receipt TTL",
            &long_receipt,
            true,
        ),
        Receipt::new("missing PID", &missing_pid, true),
        Receipt::new("invalid token", &bad_token, true),
        Receipt::raw("fresh malformed", b"{".to_vec(), false),
    ];
    #[cfg(unix)]
    let mut rows = rows;
    #[cfg(unix)]
    if rustix::process::geteuid().as_raw() != 0 {
        let mut unreadable = Receipt::new("fresh unreadable", &lease(FRESH), false);
        unreadable.file = FixtureFile::Unreadable;
        rows.push(unreadable);
    }
    #[cfg(target_os = "linux")]
    {
        let live = process_receipt(std::process::id(), FRESH)?;
        let mut exited = Command::new("sleep").arg("60").spawn()?;
        let observed = process_receipt(exited.id(), FRESH);
        exited.kill()?;
        exited.wait()?;
        let dead = observed?;
        let mut foreign = dead.clone();
        foreign["host_identity"] = json!("0".repeat(64));
        let mut legacy = lease(FRESH);
        legacy["pid"] = dead["pid"].clone();
        let mut reused = live.clone();
        reused["process_start_identity"] = json!("0");
        let mut expired_live = live.clone();
        expired_live["created_at"] = json!(EXPIRED);
        rows.extend(
            [
                Receipt::new("same host live", &live, false),
                Receipt::new("same host live but expired", &expired_live, true),
                Receipt::new("foreign host dead PID", &foreign, false),
                Receipt::new("dead PID without host identity", &legacy, false),
                Receipt {
                    status: Status::DeadOwner,
                    ..Receipt::new("same host dead", &dead, false)
                },
                Receipt {
                    status: Status::DeadOwner,
                    ..Receipt::new("same host reused PID", &reused, false)
                },
            ]
            .map(|row| Receipt {
                owner_evidence: true,
                ..row
            }),
        );
    }
    Ok(rows)
}

#[cfg(target_os = "linux")]
fn process_receipt(pid: u32, timestamp: &str) -> TestResult<Value> {
    use sha2::{Digest as _, Sha256};
    use std::fmt::Write as _;

    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let namespace = fs::read_link("/proc/self/ns/pid")?;
    let digest = Sha256::digest(format!("{}:{}", boot.trim(), namespace.display()));
    let mut host = String::new();
    for byte in digest {
        write!(host, "{byte:02x}")?;
    }
    let process_fields = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let start = process_fields
        .rsplit_once(')')
        .and_then(|(_, fields)| fields.split_whitespace().nth(19))
        .ok_or("fixture process start field")?;
    Ok(json!({
        "id":ID, "pid":pid, "owner":"fixture", "created_at":timestamp, "ttl_seconds":1,
        "host_identity":host,
        "process_start_identity":start
    }))
}

struct Writer {
    args: &'static [&'static str],
    native_command: &'static str,
    native_force: &'static str,
    id: &'static str,
}

const WRITERS: &[Writer] = &[
    Writer {
        args: &["update", ID, "--title", "Renamed"],
        native_command: "update",
        native_force: "--force-stale-lock",
        id: ID,
    },
    Writer {
        args: &["comments", ID, "note"],
        native_command: "comment",
        native_force: "--force-stale-lock",
        id: ID,
    },
    Writer {
        args: &[
            "create",
            "--id",
            "sample-new",
            "--title",
            "New",
            "--type",
            "Task",
        ],
        native_command: "create",
        native_force: "",
        id: "sample-new",
    },
    Writer {
        args: &["files", ID, "--add", "src/main.rs"],
        native_command: "files",
        native_force: "--force",
        id: ID,
    },
    Writer {
        args: &["docs", ID, "--add", "docs/notes.md"],
        native_command: "docs",
        native_force: "--force",
        id: ID,
    },
    Writer {
        args: &[
            "files",
            ID,
            "--add",
            "notes.md",
            "--note",
            "second note",
            "--note-conflict",
            "append",
        ],
        native_command: "files",
        native_force: "--force",
        id: ID,
    },
    Writer {
        args: &["test", ID, "--add", "cargo test"],
        native_command: "test",
        native_force: "--force",
        id: ID,
    },
    Writer {
        args: &["claim", ID],
        native_command: "claim",
        native_force: "--force",
        id: ID,
    },
    Writer {
        args: &["release", ID],
        native_command: "release",
        native_force: "--force",
        id: ID,
    },
    Writer {
        args: &["close", ID, "Done", "--validate-close", "off"],
        native_command: "close",
        native_force: "--force",
        id: ID,
    },
    Writer {
        args: &["start-task", ID],
        native_command: "start-task",
        native_force: "--force",
        id: ID,
    },
    Writer {
        args: &["pause-task", ID],
        native_command: "pause-task",
        native_force: "--force",
        id: ID,
    },
];

struct Fixture {
    entry: PathBuf,
    seed: TempDir,
}

impl Fixture {
    fn new() -> TestResult<Option<Self>> {
        let entry = if let Some(package) = std::env::var_os("PM_LOCK_RECLAIM_ORACLE") {
            let package = PathBuf::from(package).canonicalize()?;
            let metadata: Value = serde_json::from_slice(&fs::read(package.join("package.json"))?)?;
            assert_eq!(metadata["name"], "@unbrained/pm-cli");
            assert_eq!(metadata["version"], "2026.12.31");
            package.join("dist/cli.js")
        } else if let Some(cli) = published_cli::published_cli_or_skip("Item lock reclamation") {
            cli.package_root.join("dist/cli.js")
        } else {
            return Ok(None);
        };
        let fixture = Self {
            entry,
            seed: tempfile::tempdir()?,
        };
        let root = fixture.seed.path();
        for args in [
            &["init", "sample-", "--defaults"][..],
            &[
                "create", "--id", ID, "--title", "Owned", "--type", "Task", "--author", "alpha",
            ],
            &["claim", ID, "--author", "alpha"],
            &[
                "files",
                ID,
                "--add",
                "notes.md",
                "--note",
                "first note",
                "--author",
                "alpha",
            ],
        ] {
            let output = fixture.command(false, root, args).output()?;
            assert_output(&output, Decision::Reclaim);
        }
        Ok(Some(fixture))
    }

    fn tracker(&self, preset: &str, required: bool) -> TestResult<TempDir> {
        let root = tempfile::tempdir()?;
        let pm = root.path().join(".agents/pm");
        fs::create_dir_all(&pm)?;
        for folder in ["locks", "tasks", "history", "schema"] {
            fs::create_dir(pm.join(folder))?;
        }
        for path in ["tasks/sample-own.toon", "history/sample-own.jsonl"] {
            fs::copy(
                self.seed.path().join(".agents/pm").join(path),
                pm.join(path),
            )?;
        }
        for entry in fs::read_dir(self.seed.path().join(".agents/pm/schema"))? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                fs::copy(entry.path(), pm.join("schema").join(entry.file_name()))?;
            }
        }
        let mut settings: Value = serde_json::from_slice(&fs::read(
            self.seed.path().join(".agents/pm/settings.json"),
        )?)?;
        settings["locks"] = json!({"wait_ms":0,"ttl_seconds":1800});
        settings["governance"] = json!({"preset":preset,"force_required_for_stale_lock":required});
        fs::write(pm.join("settings.json"), serde_json::to_vec(&settings)?)?;
        Ok(root)
    }

    fn command(&self, native: bool, root: &Path, args: &[&str]) -> Command {
        let mut command = if native {
            Command::new(env!("CARGO_BIN_EXE_pm-rust"))
        } else {
            let mut command = Command::new(
                std::env::var_os("PM_NODE_INTERPRETER").unwrap_or_else(|| "node".into()),
            );
            command.arg(&self.entry).arg("--no-extensions");
            command
        };
        process_environment::isolate_environment(&mut command);
        command
            .current_dir(root)
            .env("PM_TELEMETRY_DISABLED", "1")
            .env("PM_SENTRY_DISABLED", "1")
            .env("PM_GLOBAL_PATH", root.join(".global-pm"))
            .arg("--pm-path")
            .arg(root.join(".agents/pm"))
            .args(args);
        if !native || !matches!(args[0], "create" | "update" | "comment") {
            command.arg("--json");
        }
        command
    }

    fn compare(
        &self,
        writer: &Writer,
        row: &Receipt,
        preset: &str,
        required: bool,
        force: bool,
    ) -> TestResult {
        let expected = row.decision(required, force);
        for native in [false, true] {
            let root = self.tracker(preset, required)?;
            let lock = row.plant(root.path(), writer.id)?;
            let locked_bytes = fs::read(&lock).ok();
            let item = root
                .path()
                .join(format!(".agents/pm/tasks/{}.toon", writer.id));
            let original_item = fs::read(&item).ok();
            let history = root
                .path()
                .join(format!(".agents/pm/history/{}.jsonl", writer.id));
            let before = fs::read(&history).ok();
            let mut args = writer.args.to_vec();
            if native {
                args[0] = writer.native_command;
            }
            args.extend(["--author", "alpha"]);
            if force {
                args.push(if native {
                    writer.native_force
                } else {
                    "--force"
                });
            }
            let output = self.command(native, root.path(), &args).output()?;
            let result = if native { "native" } else { "published" };
            assert_eq!(
                output.status.success(),
                expected == Decision::Reclaim,
                "{result} {args:?} / {} / {preset}: {}",
                row.name,
                diagnostics(&output)
            );
            assert_output(&output, expected);
            if expected == Decision::Reclaim {
                assert!(!lock.exists(), "{result} retained a reclaimed lease");
            } else {
                assert!(lock.exists(), "{result} removed the incumbent");
                if row.file != FixtureFile::Unreadable {
                    assert_eq!(fs::read(lock).ok(), locked_bytes);
                }
                assert_eq!(
                    fs::read(item).ok(),
                    original_item,
                    "{result} wrote refused item"
                );
                assert_eq!(
                    fs::read(history).ok(),
                    before,
                    "{result} wrote refused history"
                );
            }
        }
        Ok(())
    }
}

fn diagnostics(output: &Output) -> String {
    format!(
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn assert_output(output: &Output, expected: Decision) {
    if expected == Decision::Reclaim {
        assert_eq!(output.status.code(), Some(0), "{}", diagnostics(output));
    } else {
        assert_eq!(output.status.code(), Some(4), "{}", diagnostics(output));
        let code = if expected == Decision::Override {
            "stale_lock_requires_override"
        } else {
            "lock_conflict"
        };
        if let Ok(payload) = serde_json::from_slice::<Value>(&output.stderr) {
            assert_eq!(payload["code"], code, "{}", diagnostics(output));
        } else {
            let detail = if expected == Decision::Override {
                " is stale"
            } else {
                " is locked"
            };
            assert!(
                String::from_utf8_lossy(&output.stderr).contains(detail),
                "{}",
                diagnostics(output)
            );
        }
    }
}

fn compare_recovery_table(required: bool, owner_evidence: bool) -> TestResult {
    let Some(fixture) = Fixture::new()? else {
        return Ok(());
    };
    for row in cases()? {
        if row.owner_evidence == owner_evidence {
            for writer in WRITERS {
                fixture.compare(writer, &row, "custom", required, false)?;
            }
        }
    }
    Ok(())
}

#[test]
fn automatic_recovery_expiry_and_shape() -> TestResult {
    compare_recovery_table(false, false)
}

#[test]
fn governed_recovery_expiry_and_shape() -> TestResult {
    compare_recovery_table(true, false)
}

#[cfg(target_os = "linux")]
#[test]
fn automatic_recovery_owner_evidence() -> TestResult {
    compare_recovery_table(false, true)
}

#[cfg(target_os = "linux")]
#[test]
fn governed_recovery_owner_evidence() -> TestResult {
    compare_recovery_table(true, true)
}

#[test]
fn explicit_override_and_builtin_presets() -> TestResult {
    let Some(fixture) = Fixture::new()? else {
        return Ok(());
    };
    let expired = Receipt::new("expired", &lease(EXPIRED), true);
    let fresh = Receipt {
        file: FixtureFile::OldMtime,
        ..Receipt::new("fresh despite old mtime", &lease(FRESH), false)
    };
    for writer in WRITERS {
        if !writer.native_force.is_empty() {
            fixture.compare(writer, &expired, "custom", true, true)?;
            fixture.compare(writer, &fresh, "custom", true, true)?;
        }
    }
    for (preset, required) in [("default", true), ("strict", true), ("minimal", false)] {
        fixture.compare(&WRITERS[0], &expired, preset, required, false)?;
    }
    Ok(())
}

#[test]
fn receipt_initialization_and_unreadable_leases_match_oracle() -> TestResult {
    let Some(fixture) = Fixture::new()? else {
        return Ok(());
    };
    let writer = &WRITERS[0];
    for (name, bytes) in [("empty", b"".as_slice()), ("partial JSON", b"{".as_slice())] {
        let fresh = Receipt::raw(name, bytes.to_vec(), false);
        fixture.compare(writer, &fresh, "custom", false, false)?;
        fixture.compare(writer, &fresh, "custom", true, true)?;
        let old = Receipt {
            file: FixtureFile::OldMtime,
            status: Status::Expired,
            ..fresh
        };
        fixture.compare(writer, &old, "custom", true, false)?;
        fixture.compare(writer, &old, "custom", true, true)?;
    }
    #[cfg(unix)]
    if rustix::process::geteuid().as_raw() != 0 {
        let mut row = Receipt::new("unreadable", &lease(FRESH), false);
        row.file = FixtureFile::Unreadable;
        fixture.compare(writer, &row, "custom", true, true)?;
        row.file = FixtureFile::OldUnreadable;
        fixture.compare(writer, &row, "custom", false, false)?;
        fixture.compare(writer, &row, "custom", true, true)?;
    }
    Ok(())
}

#[test]
fn native_create_respects_stale_lock_override() -> TestResult {
    let Some(fixture) = Fixture::new()? else {
        return Ok(());
    };
    let root = fixture.tracker("strict", true)?;
    let writer = &WRITERS[2];
    let row = Receipt::new("expired create lease", &lease(EXPIRED), true);
    let lock = row.plant(root.path(), writer.id)?;
    let incumbent = fs::read(&lock)?;
    let mut args = writer.args.to_vec();
    args.extend(["--author", "alpha"]);
    assert_output(
        &fixture.command(true, root.path(), &args).output()?,
        Decision::Override,
    );
    assert_eq!(fs::read(&lock)?, incumbent);
    args.push("--force-stale-lock");
    assert_output(
        &fixture.command(true, root.path(), &args).output()?,
        Decision::Reclaim,
    );
    assert!(!lock.exists());
    assert!(
        root.path()
            .join(".agents/pm/tasks/sample-new.toon")
            .is_file()
    );
    Ok(())
}

/// The published CLI treats an invalid date as stale immediately. Rust waits for the file TTL.
#[test]
fn aged_fallback_receipts_match_published_claim() -> TestResult {
    let Some(fixture) = Fixture::new()? else {
        return Ok(());
    };
    let claim = Writer {
        args: &["claim", ID],
        native_command: "claim",
        native_force: "--force",
        id: ID,
    };
    let nested = format!("{}0{}", "[".repeat(150), "]".repeat(150));
    for (name, timestamp, extension) in [
        ("invalid month", "2026-13-01T00:00:00Z", "null"),
        ("invalid text", "not a date 7x", "null"),
        ("old named date", "Dec 23, 2000 05:00:00 GMT", "null"),
        ("number limit", EXPIRED, "1e999"),
        ("nesting limit", EXPIRED, nested.as_str()),
    ] {
        let json = lease(timestamp).to_string();
        let bytes = format!("{{\"extension\":{extension},{}", &json[1..]).into_bytes();
        let mut row = Receipt::raw(name, bytes, true);
        row.file = FixtureFile::OldMtime;
        for (preset, required, force) in [
            ("minimal", false, false),
            ("strict", true, false),
            ("strict", true, true),
        ] {
            fixture.compare(&claim, &row, preset, required, force)?;
        }
    }
    Ok(())
}

// The native unit test supplies the same instants to its internal clock seam.
#[test]
fn published_recovery_expires_after_the_exact_ttl_boundary() -> TestResult {
    let Some(fixture) = Fixture::new()? else {
        return Ok(());
    };
    let root = fixture.tracker("minimal", false)?;
    let receipt = Receipt::new("expiry boundary", &lease("2026-02-01T00:00:00.000Z"), false);
    let lock = receipt.plant(root.path(), ID)?;
    fs::write(
        root.path().join("clock.mjs"),
        "Date.now = () => Date.parse(process.env.PM_LOCK_ORACLE_CLOCK);",
    )?;
    for (clock, expected) in [
        ("2026-02-01T00:30:00.000Z", Decision::Keep),
        ("2026-02-01T00:30:00.001Z", Decision::Reclaim),
    ] {
        let output = fixture
            .command(
                false,
                root.path(),
                &["update", ID, "--title", "Renamed", "--author", "alpha"],
            )
            .env("NODE_OPTIONS", "--import=./clock.mjs")
            .env("PM_LOCK_ORACLE_CLOCK", clock)
            .output()?;
        assert_output(&output, expected);
    }
    assert!(!lock.exists());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn only_one_contender_reclaims_and_both_comment_writes_survive() -> TestResult {
    let Some(fixture) = Fixture::new()? else {
        return Ok(());
    };
    let mut receipt = process_receipt(std::process::id(), EXPIRED)?;
    // The test process is alive but cannot be the original process with this start tick.
    receipt["process_start_identity"] = json!("0");
    let expired_dead = Receipt::new("expired original owner", &receipt, true);
    for native in [false, true] {
        let root = fixture.tracker("custom", false)?;
        let lock = expired_dead.plant(root.path(), ID)?;
        let comments = if native { "comment" } else { "comments" };
        let contenders = ["race-alpha-evidence", "race-beta-evidence"].map(|text| {
            fixture
                .command(
                    native,
                    root.path(),
                    &[comments, ID, text, "--author", "alpha"],
                )
                .env("PM_LOCK_WAIT_MS", "5000")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
        });
        for contender in contenders {
            assert_output(&contender?.wait_with_output()?, Decision::Reclaim);
        }
        let audits = fs::read_dir(root.path().join(".agents/pm/locks/recoveries"))?
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(audits.len(), 1);
        let audit: Value = serde_json::from_slice(&fs::read(audits[0].path())?)?;
        assert_eq!(audit["event"], "owner_dead_recovery_attempt");
        assert_eq!(audit["lock"], receipt);
        let pm = root.path().join(".agents/pm");
        let item = fs::read_to_string(pm.join("tasks/sample-own.toon"))?;
        let history = fs::read_to_string(pm.join("history/sample-own.jsonl"))?;
        let entries = history
            .lines()
            .map(serde_json::from_str::<Value>)
            .collect::<Result<Vec<_>, _>>()?;
        let comments = entries
            .iter()
            .filter(|entry| entry["op"] == "comment_add")
            .collect::<Vec<_>>();
        let [first, second] = comments.as_slice() else {
            return Err("expected two durable comment events".into());
        };
        let first_hash = first["after_hash"]
            .as_str()
            .ok_or("missing first after-hash")?;
        assert_eq!(second["before_hash"], first_hash);
        for text in ["race-alpha-evidence", "race-beta-evidence"] {
            assert_eq!(item.matches(text).count(), 1);
            assert!(history.contains(text));
        }
        assert!(!lock.exists());
    }
    Ok(())
}
