//! Kernel identity receipts remain conservative for missing or foreign coordinates.
use super::*;

#[test]
/// Incomplete and foreign process receipts cannot authorize early recovery.
fn malformed_receipts_are_unknown() {
    for value in [
        serde_json::json!(null),
        serde_json::json!({"pid":0}),
        serde_json::json!({"pid":-1}),
        serde_json::json!({"pid":1}),
        serde_json::json!({"pid":1,"host_identity":"foreign","process_start_identity":"0"}),
        serde_json::json!({"pid":1,"host_identity":"foreign","process_start_identity":"bad"}),
    ] {
        assert_eq!(inspect(&value), "unknown");
    }
}

#[cfg(target_os = "linux")]
#[test]
/// Kernel observations distinguish a live process, PID reuse and a reaped child.
fn kernel_receipts_distinguish_live_dead_and_reused_processes()
-> Result<(), Box<dyn std::error::Error>> {
    let mut identity = capture();
    identity["pid"] = serde_json::json!(std::process::id());
    assert_eq!(inspect(&identity), "alive");
    identity["process_start_identity"] = serde_json::json!("0");
    assert_eq!(inspect(&identity), "dead");
    let mut child = std::process::Command::new("sh")
        .args(["-c", "exit 0"])
        .spawn()?;
    identity["pid"] = serde_json::json!(child.id());
    child.wait()?;
    assert_eq!(inspect(&identity), "dead");
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
/// Malformed procfs fields cannot produce trusted host or process coordinates.
fn malformed_kernel_coordinates_are_refused() {
    for raw in ["", "(name)", "(name) x", "(broken"] {
        assert_eq!(process_start(raw), None);
    }
    assert_eq!(
        process_start(&format!(
            "123 (parenthesized (name)) {} 456",
            vec!["0"; 19].join(" ")
        )),
        Some("456".to_owned())
    );
    assert_eq!(
        process_start(&format!("123 (name) {} bad", vec!["0"; 19].join(" "))),
        None
    );
    for (boot, ns) in [
        ("", "bad"),
        ("", "pid:[1]"),
        ("00000000-0000-0000-0000-00000000000A", "pid:[1]"),
        ("00000000-0000-0000-0000-000000000000", "pid:[]"),
        ("00000000-0000-0000-0000-000000000000", "pid:[bad]"),
        ("00000000-0000-0000-0000-00000000000Z", "pid:[1]"),
    ] {
        assert_eq!(host_identity(boot, ns, ""), None);
    }
}

#[cfg(target_os = "linux")]
#[test]
/// Unavailable kernel observations and permission failures remain conservatively unknown.
fn inaccessible_kernel_coordinates_never_authorize_recovery()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::symlink;
    let scratch = tempfile::tempdir()?;
    assert_eq!(capture_at(scratch.path()), serde_json::json!({}));
    let boot = "00000000-0000-0000-0000-000000000000";
    std::fs::create_dir_all(scratch.path().join("sys/kernel/random"))?;
    std::fs::write(scratch.path().join("sys/kernel/random/boot_id"), boot)?;
    assert_eq!(current_host(scratch.path()), None);
    std::fs::create_dir_all(scratch.path().join("self/ns"))?;
    symlink("pid:[1]", scratch.path().join("self/ns/pid"))?;
    std::fs::write(scratch.path().join("self/stat"), "bad")?;
    assert_eq!(capture_at(scratch.path()), serde_json::json!({}));
    let value = serde_json::json!({"pid":1,"host_identity":host_identity(boot,"pid:[1]",""),"process_start_identity":"1"});
    assert_eq!(
        inspect_at(&value, scratch.path(), |_| Err(rustix::io::Errno::PERM)),
        "unknown"
    );
    assert_eq!(inspect_at(&value, scratch.path(), |_| Ok(())), "unknown");
    std::fs::create_dir(scratch.path().join("1"))?;
    std::fs::write(scratch.path().join("1/stat"), "broken")?;
    assert_eq!(inspect_at(&value, scratch.path(), |_| Ok(())), "unknown");
    assert_eq!(host_identity(boot, "pid:[1", ""), None);
    assert_eq!(
        capture()
            .get("host_identity")
            .and_then(Value::as_str)
            .map(str::len),
        Some(64)
    );
    for value in [
        serde_json::json!({"pid":1,"host_identity":"h"}),
        serde_json::json!({"pid":1,"host_identity":"h","process_start_identity":""}),
        serde_json::json!({"pid":9_223_372_036_854_775_807_i64}),
    ] {
        assert_eq!(inspect(&value), "unknown");
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
/// The time namespace and the numbering of procfs decide as in the published CLI, whose
/// `captureProcessIdentity` gives these digests for the same kernel answers.
fn kernel_namespaces_identify_an_owner_as_the_published_cli_does()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::symlink;
    const INITIAL: &str = "23315b7fd696d7066e5d6e69d302b002594206182b8698bd7c96884c0427310f";
    const SHIFTED: &str = "434cf43eb474832a8e241dd3dce9b63321db82ed87f7c96895b32cec123c4030";
    let scratch = tempfile::tempdir()?;
    let root = scratch.path();
    let id = std::process::id();
    std::fs::create_dir_all(root.join("sys/kernel/random"))?;
    std::fs::write(
        root.join("sys/kernel/random/boot_id"),
        "00000000-0000-0000-0000-000000000000\n",
    )?;
    std::fs::create_dir_all(root.join("self/ns"))?;
    symlink("pid:[1]", root.join("self/ns/pid"))?;
    std::fs::create_dir(root.join(id.to_string()))?;
    let stat = format!("{id} (name) {} 456", vec!["0"; 19].join(" "));
    std::fs::write(root.join("self/stat"), &stat)?;
    std::fs::write(root.join(format!("{id}/stat")), stat)?;
    let status = root.join("self/status");
    std::fs::write(&status, format!("Name:\tname\nPid:\t{id}\nNSpid:\t{id}\n"))?;
    let time = root.join("self/ns/time");
    for (namespace, host) in [
        (None, INITIAL),
        (Some("time:[4026531834]"), INITIAL),
        (Some("time:[5]"), SHIFTED),
    ] {
        if let Some(namespace) = namespace {
            symlink(namespace, &time)?;
        }
        let mut owner = capture_at(root);
        assert_eq!(
            owner,
            serde_json::json!({"host_identity":host,"process_start_identity":"456"})
        );
        owner["pid"] = serde_json::json!(id);
        assert_eq!(inspect_at(&owner, root, |_| Ok(())), "alive");
        if namespace.is_some() {
            std::fs::remove_file(&time)?;
        }
    }
    let mut owner = capture_at(root);
    owner["pid"] = serde_json::json!(id);
    // A namespace that cannot be read names no host, and a start alone proves nothing.
    std::fs::write(&time, "no link")?;
    assert_eq!(
        capture_at(root),
        serde_json::json!({"process_start_identity":"456"})
    );
    assert_eq!(inspect_at(&owner, root, |_| Ok(())), "unknown");
    std::fs::remove_file(&time)?;
    // The procfs of an outer namespace lists another process under the same number.
    std::fs::write(&status, format!("Pid:\t9\nNSpid:\t9\t{id}\n"))?;
    assert_eq!(capture_at(root), serde_json::json!({}));
    assert_eq!(inspect_at(&owner, root, |_| Ok(())), "unknown");
    // A kernel without the list is taken by the number alone.
    std::fs::write(&status, format!("Pid:\t{id}\n"))?;
    assert_eq!(inspect_at(&owner, root, |_| Ok(())), "alive");
    Ok(())
}
