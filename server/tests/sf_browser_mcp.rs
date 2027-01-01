//! `sf browser-mcp` launcher: creates the folder, enters it and execs the command.

#[test]
fn browser_mcp_execs_in_dir() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("a");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_sf"))
        .args(["browser-mcp", "--dir"])
        .arg(&dir)
        .args(["--", "/bin/sh", "-c", "pwd -P; echo token=${SF_TOKEN:-none}"])
        .env("SF_TOKEN", "secret")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let text = String::from_utf8(out.stdout).unwrap();
    let mut lines = text.lines();
    assert_eq!(std::path::PathBuf::from(lines.next().unwrap()), dir.canonicalize().unwrap());
    // The Playwright process does not see the agent token
    assert_eq!(lines.next(), Some("token=none"));
}
