//! Conservative boot, PID namespace and process-start receipts for item locks.
use serde_json::Value;

#[cfg(test)]
std::thread_local! {
    /// Counts real owner observations on this test thread without changing classification.
    pub(crate) static INSPECT_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Extracts Linux field 22 after the potentially parenthesized process name.
#[cfg(target_os = "linux")]
fn process_start(raw: &str) -> Option<String> {
    let (_, fields) = raw.rsplit_once(')')?;
    let start = fields.split_whitespace().nth(19)?;
    start
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| start.to_owned())
}

/// The time namespace every process starts in. The kernel gives it this fixed number.
#[cfg(target_os = "linux")]
const INITIAL_TIME_NAMESPACE: &str = "time:[4026531834]";

/// Hashes validated kernel coordinates without exposing host names.
#[cfg(target_os = "linux")]
fn host_identity(boot: &str, namespace: &str, time: &str) -> Option<String> {
    let boot = boot.trim();
    let pid = namespace.strip_prefix("pid:[")?.strip_suffix(']')?;
    if boot.len() != 36
        || !boot
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase() || byte == b'-')
        || pid.is_empty()
        || !pid.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    Some(crate::history::sha256_digest(
        format!("{boot}:{namespace}{time}").as_bytes(),
    ))
}

/// Reads only coordinates the running kernel can verify in this namespace.
#[cfg(target_os = "linux")]
fn current_host(root: &std::path::Path) -> Option<String> {
    let boot = std::fs::read_to_string(root.join("sys/kernel/random/boot_id")).ok()?;
    let namespace = std::fs::read_link(root.join("self/ns/pid")).ok()?;
    // The kernel shifts a start tick by the offset of the time namespace that reads it.
    let time = match std::fs::read_link(root.join("self/ns/time")) {
        Ok(namespace) if namespace.as_os_str() == INITIAL_TIME_NAMESPACE => String::new(),
        Ok(namespace) => format!(":{}", namespace.to_string_lossy()),
        // A kernel without such namespaces adds nothing, so earlier receipts keep matching.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return None,
    };
    host_identity(&boot, &namespace.to_string_lossy(), &time)
}

/// Whether procfs numbers processes as this process does. The mount of an outer PID
/// namespace lists one number for each namespace, and there the same number names
/// another process.
#[cfg(target_os = "linux")]
fn numbers_this_namespace(root: &std::path::Path) -> bool {
    let status = std::fs::read_to_string(root.join("self/status")).unwrap_or_default();
    let field = |name| status.lines().find_map(|line| line.strip_prefix(name));
    field("NSpid:")
        .or_else(|| field("Pid:"))
        .is_some_and(|numbers| numbers.trim() == std::process::id().to_string())
}

/// Reads when a process started, counted from the boot of this host.
#[cfg(target_os = "linux")]
fn start_of(root: &std::path::Path, process: &str) -> Option<String> {
    std::fs::read_to_string(root.join(process).join("stat"))
        .ok()
        .filter(|_| numbers_this_namespace(root))
        .and_then(|raw| process_start(&raw))
}

/// Captures what this host can verify later, and nothing on unsupported hosts.
pub(crate) fn capture() -> Value {
    #[cfg(target_os = "linux")]
    {
        capture_at(std::path::Path::new("/proc"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        serde_json::json!({})
    }
}

/// Captures a receipt from one procfs mount, leaving inaccessible coordinates unknown.
#[cfg(target_os = "linux")]
fn capture_at(root: &std::path::Path) -> Value {
    // A host without a start proves nothing later, and a start alone is no complete identity.
    match (current_host(root), start_of(root, "self")) {
        (Some(host), Some(start)) => {
            serde_json::json!({"host_identity":host,"process_start_identity":start})
        }
        (None, Some(start)) => serde_json::json!({"process_start_identity":start}),
        (_, None) => serde_json::json!({}),
    }
}

/// Classifies only a matching boot/namespace and a valid original-process receipt.
pub(crate) fn inspect(value: &Value) -> &'static str {
    #[cfg(test)]
    INSPECT_CALLS.with(|count| count.set(count.get() + 1));
    #[cfg(target_os = "linux")]
    {
        inspect_at(
            value,
            std::path::Path::new("/proc"),
            rustix::process::test_kill_process,
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = value;
        "unknown"
    }
}

/// Separates process observation from classification for inaccessible-kernel fault probes.
#[cfg(target_os = "linux")]
fn inspect_at(
    value: &Value,
    root: &std::path::Path,
    probe: fn(rustix::process::Pid) -> rustix::io::Result<()>,
) -> &'static str {
    let Some(pid) = value["pid"]
        .as_i64()
        .and_then(|pid| i32::try_from(pid).ok())
        .filter(|pid| *pid > 0)
        .and_then(rustix::process::Pid::from_raw)
    else {
        return "unknown";
    };
    let Some(host) = value["host_identity"].as_str() else {
        return "unknown";
    };
    let Some(start) = value["process_start_identity"]
        .as_str()
        .filter(|start| !start.is_empty() && start.bytes().all(|byte| byte.is_ascii_digit()))
    else {
        return "unknown";
    };
    if current_host(root).as_deref() != Some(host) {
        return "unknown";
    }
    match probe(pid) {
        Err(rustix::io::Errno::SRCH) => return "dead",
        Err(_) => return "unknown",
        Ok(()) => {}
    }
    let current = start_of(root, &pid.as_raw_nonzero().to_string());
    match current.as_deref() {
        None => "unknown",
        Some(current) if current == start => "alive",
        Some(_) => "dead",
    }
}

#[cfg(test)]
#[path = "../tests/support/lock_owner_unit.rs"]
mod tests;
