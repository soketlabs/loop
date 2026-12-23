#![cfg(unix)]

use std::sync::{Arc, Mutex};

use loop_agent::harness::env::HostExecutionEnv;
use loop_agent::harness::types::{ExecutionEnv, ShellExecOptions};
use loop_agent::harness::utils::execute_shell_with_capture;
use loop_agent::harness::Shell;

const OUTPUT_CAP: usize = 1024 * 1024;

#[tokio::test]
async fn utf8_multibyte_across_8kib_pipe_boundary_is_not_corrupted() {
    let dir = tempfile::tempdir().unwrap();

    // Place a 4-byte emoji across byte 8192 (bytes 8190..8194), followed by a
    // dense stream of 4-byte emojis so mid-character splits occur for any read
    // buffer size, plus 3-byte Euro signs across boundaries on stderr.
    let mut stdout_expected = "a".repeat(8190);
    stdout_expected.push('🦀');
    stdout_expected.push_str(&"b".repeat(8189));
    stdout_expected.push('€');
    stdout_expected.push_str(&"🦀".repeat(4_000));
    stdout_expected.push_str("END");
    std::fs::write(dir.path().join("stdout.txt"), &stdout_expected).unwrap();

    let mut stderr_expected = "c".repeat(8191);
    stderr_expected.push('€');
    stderr_expected.push_str(&"€".repeat(6_000));
    stderr_expected.push_str("TAIL");
    std::fs::write(dir.path().join("stderr.txt"), &stderr_expected).unwrap();

    let env = HostExecutionEnv::new(dir.path());
    let output = env
        .exec(
            "cat stdout.txt; cat stderr.txt >&2",
            ShellExecOptions::default(),
        )
        .await
        .unwrap();

    assert_eq!(output.exit_code, 0);
    assert!(!output.truncated);
    assert_eq!(output.stdout, stdout_expected);
    assert_eq!(output.stderr, stderr_expected);
}

#[tokio::test]
async fn truncated_utf8_at_eof_and_control_bytes_are_sanitized() {
    let dir = tempfile::tempdir().unwrap();
    // Valid prefix, NUL control byte, preserved \t/\n/\r, invalid 0xFF, valid
    // multibyte char, and truncated 2-byte prefix of a 4-byte sequence at EOF.
    let raw: Vec<u8> = [
        b"hi\x00\t\n\r".as_slice(),
        &[0xFF],
        "🦀".as_bytes(),
        &[0xF0, 0x9F],
    ]
    .concat();
    std::fs::write(dir.path().join("raw.bin"), &raw).unwrap();

    let env = HostExecutionEnv::new(dir.path());
    let output = env
        .exec("cat raw.bin", ShellExecOptions::default())
        .await
        .unwrap();

    assert_eq!(output.exit_code, 0);
    assert_eq!(output.stdout, "hi\u{FFFD}\t\n\r\u{FFFD}🦀\u{FFFD}");
}

#[tokio::test]
async fn output_cap_exact_boundary_and_multibyte_edge_cases() {
    let dir = tempfile::tempdir().unwrap();
    let env = HostExecutionEnv::new(dir.path());

    // Exact 1 MiB fits without truncation.
    std::fs::write(dir.path().join("exact.txt"), vec![b'a'; OUTPUT_CAP]).unwrap();
    let exact = env
        .exec("cat exact.txt", ShellExecOptions::default())
        .await
        .unwrap();
    assert!(!exact.truncated);
    assert_eq!(exact.stdout.len(), OUTPUT_CAP);

    // 1 MiB + 1 byte sets truncated.
    std::fs::write(dir.path().join("plus1.txt"), vec![b'a'; OUTPUT_CAP + 1]).unwrap();
    let plus1 = env
        .exec("cat plus1.txt", ShellExecOptions::default())
        .await
        .unwrap();
    assert!(plus1.truncated);
    assert_eq!(plus1.stdout.len(), OUTPUT_CAP);

    // Multibyte char straddling OUTPUT_CAP stops cleanly before it and does not
    // append trailing ASCII bytes after skipping the char.
    let mut straddle = vec![b'a'; OUTPUT_CAP - 2];
    straddle.extend_from_slice("🦀Z".as_bytes());
    std::fs::write(dir.path().join("straddle.txt"), &straddle).unwrap();
    let out = env
        .exec("cat straddle.txt", ShellExecOptions::default())
        .await
        .unwrap();
    assert!(out.truncated);
    assert_eq!(out.stdout.len(), OUTPUT_CAP - 2);
    assert!(!out.stdout.contains('Z'));

    // Exact 1 MiB followed by an incomplete UTF-8 sequence at EOF sets truncated.
    let mut eof_over = vec![b'a'; OUTPUT_CAP];
    eof_over.extend_from_slice(&[0xF0, 0x9F]);
    std::fs::write(dir.path().join("eof_over.bin"), &eof_over).unwrap();
    let out = env
        .exec("cat eof_over.bin", ShellExecOptions::default())
        .await
        .unwrap();
    assert!(out.truncated);
    assert_eq!(out.stdout.len(), OUTPUT_CAP);
}

#[tokio::test]
async fn execute_shell_with_capture_propagates_env_truncation_flag() {
    let dir = tempfile::tempdir().unwrap();
    // Write 1.25 MiB (exceeds HostExecutionEnv's 1 MiB cap) and ask capture
    // for a 2 MiB max_bytes limit so only env.exec() truncates.
    let payload = vec![b'x'; 1280 * 1024];
    std::fs::write(dir.path().join("over_cap.txt"), &payload).unwrap();

    let env: Arc<dyn ExecutionEnv> = Arc::new(HostExecutionEnv::new(dir.path()));
    let captured = execute_shell_with_capture(
        env,
        "cat over_cap.txt",
        ShellExecOptions::default(),
        Some(2 * 1024 * 1024),
    )
    .await
    .unwrap();

    assert_eq!(captured.exit_code, 0);
    assert_eq!(captured.text.len(), OUTPUT_CAP);
    assert!(
        captured.truncated,
        "execute_shell_with_capture must preserve output.truncated when env.exec() hit its cap"
    );
}

#[tokio::test]
async fn streaming_callback_receives_capped_output_without_per_chunk_spam() {
    let dir = tempfile::tempdir().unwrap();
    let payload = vec![b'x'; 8 * 1024 * 1024];
    std::fs::write(dir.path().join("big.txt"), &payload).unwrap();

    let observed_lens = Arc::new(Mutex::new(Vec::<usize>::new()));
    let cb_lens = Arc::clone(&observed_lens);

    let env = HostExecutionEnv::new(dir.path());
    let output = env
        .exec(
            "cat big.txt",
            ShellExecOptions {
                on_output: Some(Arc::new(move |text: &str| {
                    cb_lens.lock().unwrap().push(text.len());
                })),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert_eq!(output.exit_code, 0);
    assert!(output.truncated);
    assert_eq!(output.stdout.len(), OUTPUT_CAP);

    let lens = observed_lens.lock().unwrap();
    assert!(!lens.is_empty());
    assert_eq!(lens.last().copied(), Some(OUTPUT_CAP));
    assert!(
        lens.windows(2).all(|w| w[0] <= w[1]),
        "callback lengths must be non-decreasing: {lens:?}"
    );
    // 8 MiB is 1,024 8 KiB chunks; throttling + post-cap draining should keep
    // callback invocations tiny instead of firing per chunk.
    assert!(
        lens.len() <= 32,
        "expected throttled callbacks, got {} calls: {lens:?}",
        lens.len()
    );
    let at_cap = lens.iter().filter(|&&n| n == OUTPUT_CAP).count();
    assert!(
        at_cap <= 2,
        "expected at most saturation + final callback at OUTPUT_CAP, got {at_cap}: {lens:?}"
    );
}
