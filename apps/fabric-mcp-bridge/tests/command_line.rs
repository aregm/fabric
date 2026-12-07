#![cfg(all(unix, debug_assertions))]
//! Process tests p24 and p25 of design 14.5: the command lines of a debug build in phase 2
//! (design 2.2, 14.1 B6, B12). Every run sets `HOME` to the scratch directory. Each command
//! line here either exits 64, is `config`, which reads no key, or carries `--key-dir`; the one
//! that does none of these is compiled only where there is no Keychain (design 14.1 B14).

mod support;

use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::PermissionsExt;

use ed25519_dalek::SigningKey;
use support::broker::{hex, pairing_code};
use support::scratch::Scratch;
use support::{AGENT, assert_usage_error, entries_under, pairing_codes, run_bridge};

/// The installed socket's path under `home` (design 4.1).
fn installed_socket(home: &std::path::Path) -> std::path::PathBuf {
    home.join("Library/Application Support/ai.paracels.fabric.calendar/broker/run/agent.sock")
}

/// The one stdout line of a successful `code`.
fn code_line(output: &std::process::Output) -> String {
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let text = String::from_utf8(output.stdout.clone()).expect("UTF-8");
    let line = text.strip_suffix('\n').expect("one line");
    assert!(!line.contains('\n'), "{text:?}");
    line.to_owned()
}

// p24, first part (design 14.5, 5.3, 5.4): `code --key-dir` prints the code as before: the
// code of the key in the key file, the same at every run.
#[test]
fn p24_code_with_key_dir() {
    let scratch = Scratch::new();
    let args = [
        OsStr::new("code"),
        OsStr::new("--enrollment"),
        OsStr::new(AGENT),
        OsStr::new("--key-dir"),
        scratch.key_dir.as_os_str(),
    ];
    let first = code_line(&run_bridge(&scratch.root, &args));
    assert_eq!(
        pairing_codes(&first),
        std::slice::from_ref(&first),
        "only the code"
    );

    // The key file: 64 hexadecimal digits and a line feed, no permission for anyone else.
    let key_file = scratch.key_dir.join(format!("{AGENT}.key"));
    let meta = fs::symlink_metadata(&key_file).expect("the key file");
    assert!(meta.is_file());
    assert_eq!(
        meta.permissions().mode() & 0o077,
        0,
        "{:o}",
        meta.permissions().mode()
    );
    let text = fs::read_to_string(&key_file).expect("read the key file");
    let seed_hex = text.strip_suffix('\n').expect("a line feed");
    assert_eq!(seed_hex.len(), 64);
    let seed: Vec<u8> = (0..64)
        .step_by(2)
        .map(|i| u8::from_str_radix(&seed_hex[i..i + 2], 16).expect("hex"))
        .collect();
    let seed: [u8; 32] = seed.as_slice().try_into().expect("32 bytes");
    let public = SigningKey::from_bytes(&seed).verifying_key();
    let public_key = format!("ed25519:{}", hex(public.as_bytes()));
    assert_eq!(first, pairing_code(&public_key), "design 5.3");

    let second = code_line(&run_bridge(&scratch.root, &args));
    assert_eq!(first, second, "the key is read, not made again");
    assert_eq!(entries_under(&scratch.key_dir), [key_file]);
}

// p24, second part (design 14.5, 14.1 B6): `code` with both flags is exit 64, and nothing is
// made.
#[test]
fn p24_code_with_both_flags() {
    let scratch = Scratch::new();
    let before = entries_under(&scratch.root);
    let output = run_bridge(
        &scratch.root,
        &[
            OsStr::new("code"),
            OsStr::new("--enrollment"),
            OsStr::new(AGENT),
            OsStr::new("--socket"),
            scratch.socket.as_os_str(),
            OsStr::new("--key-dir"),
            scratch.key_dir.as_os_str(),
        ],
    );
    assert_usage_error(&output, "code takes --socket or --key-dir, not both");
    assert_eq!(entries_under(&scratch.root), before);
}

// p24, last part (design 14.5, 14.1 B12, B14): not on macOS. `code --socket` at a path where
// nothing exists is exit 1 with no code, and nothing is made.
#[cfg(not(target_os = "macos"))]
#[test]
fn p24_code_socket_nothing_there() {
    let scratch = Scratch::new();
    let before = entries_under(&scratch.root);
    let output = std::process::Command::new(support::client::bridge_exe())
        .args(["code", "--enrollment", AGENT, "--socket"])
        .arg(&scratch.socket)
        .env("HOME", &scratch.root)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run the code command");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "no code: {output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(pairing_codes(&stderr).is_empty(), "{stderr}");
    assert!(
        stderr
            .lines()
            .any(|l| l.starts_with("fabric-mcp-bridge: Fabric Calendar is not running: ")),
        "{stderr}"
    );
    for line in stderr.lines() {
        assert!(
            line.starts_with("fabric-mcp-bridge: "),
            "design 2.4: {line:?}"
        );
    }
    assert_eq!(entries_under(&scratch.root), before, "nothing is made");
}

// p25, first part (design 14.5, 6, 14.1 B13): `config --socket` alone prints a text with
// `--socket` and no `--key-dir` for each client.
#[test]
fn p25_config_socket_alone() {
    let scratch = Scratch::new();
    let socket = scratch.socket.to_str().expect("a UTF-8 path");
    for client in ["claude-desktop", "claude-code", "codex"] {
        let output = run_bridge(
            &scratch.root,
            &[
                OsStr::new("config"),
                OsStr::new("--client"),
                OsStr::new(client),
                OsStr::new("--enrollment"),
                OsStr::new(AGENT),
                OsStr::new("--socket"),
                scratch.socket.as_os_str(),
            ],
        );
        assert_eq!(output.status.code(), Some(0), "{client}: {output:?}");
        let text = String::from_utf8(output.stdout).expect("UTF-8");
        assert!(text.contains("--socket"), "{client}:\n{text}");
        assert!(
            text.contains(socket),
            "{client}: the socket's path:\n{text}"
        );
        assert!(text.contains(AGENT), "{client}: the id:\n{text}");
        assert!(!text.contains("--key-dir"), "{client}:\n{text}");
        assert!(
            !text.contains(scratch.key_dir.to_str().expect("UTF-8")),
            "{client}:\n{text}"
        );
    }
}

// p25, second part (design 14.5, 2.2, 14.1 B6): `--key-dir` alone is exit 64, for serving and
// for `config`.
#[test]
fn p25_key_dir_alone_refused() {
    let scratch = Scratch::new();
    let before = entries_under(&scratch.root);
    let serving = run_bridge(
        &scratch.root,
        &[
            OsStr::new("--enrollment"),
            OsStr::new(AGENT),
            OsStr::new("--key-dir"),
            scratch.key_dir.as_os_str(),
        ],
    );
    assert_usage_error(&serving, "--key-dir needs --socket");
    for client in ["claude-desktop", "claude-code", "codex"] {
        let config = run_bridge(
            &scratch.root,
            &[
                OsStr::new("config"),
                OsStr::new("--client"),
                OsStr::new(client),
                OsStr::new("--enrollment"),
                OsStr::new(AGENT),
                OsStr::new("--key-dir"),
                scratch.key_dir.as_os_str(),
            ],
        );
        assert_usage_error(&config, "--key-dir needs --socket");
    }
    assert_eq!(entries_under(&scratch.root), before);
}

// p25, more (design 2.2, 14.1 B6): `--key-dir` with a `--socket` that is the installed
// socket's path is exit 64, also when the path is written with a doubled separator (it is
// compared by its components). `HOME` is the scratch directory, so the installed path is in
// it and does not exist.
#[test]
fn p25_key_dir_with_installed_socket_refused() {
    let scratch = Scratch::new();
    let before = entries_under(&scratch.root);
    let installed = installed_socket(&scratch.root);
    let doubled = format!(
        "{}//Library/Application Support//ai.paracels.fabric.calendar/broker/run/agent.sock",
        scratch.root.display()
    );
    for socket in [installed.as_os_str(), OsStr::new(&doubled)] {
        let serving = run_bridge(
            &scratch.root,
            &[
                OsStr::new("--enrollment"),
                OsStr::new(AGENT),
                OsStr::new("--socket"),
                socket,
                OsStr::new("--key-dir"),
                scratch.key_dir.as_os_str(),
            ],
        );
        assert_usage_error(&serving, "--key-dir cannot go with the installed socket");
        let config = run_bridge(
            &scratch.root,
            &[
                OsStr::new("config"),
                OsStr::new("--client"),
                OsStr::new("codex"),
                OsStr::new("--enrollment"),
                OsStr::new(AGENT),
                OsStr::new("--socket"),
                socket,
                OsStr::new("--key-dir"),
                scratch.key_dir.as_os_str(),
            ],
        );
        assert_usage_error(&config, "--key-dir cannot go with the installed socket");
    }
    assert_eq!(entries_under(&scratch.root), before);
}
