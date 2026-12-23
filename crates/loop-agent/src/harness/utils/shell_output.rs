//! Shell capture with truncation and optional spill of full output.

use std::path::PathBuf;
use std::sync::Arc;

use crate::harness::types::{ExecutionEnv, ShellExecOptions};
use crate::harness::utils::truncate::{format_size, truncate_tail, DEFAULT_MAX_BYTES};

/// Result of captured shell output.
#[derive(Debug, Clone)]
pub struct ShellCaptureResult {
    /// Possibly truncated stdout+stderr text for the model.
    pub text: String,
    /// Exit code.
    pub exit_code: i32,
    /// Path where full output was spilled, if truncated.
    pub spill_path: Option<PathBuf>,
    /// Whether output was truncated.
    pub truncated: bool,
}

fn push_sanitized_str(s: &str, out: &mut String) {
    if !s
        .chars()
        .any(|c| c != '\n' && c != '\t' && c != '\r' && c.is_control())
    {
        out.push_str(s);
        return;
    }
    for c in s.chars() {
        if c == '\n' || c == '\t' || c == '\r' || !c.is_control() {
            out.push(c);
        } else {
            out.push('\u{FFFD}');
        }
    }
}

/// Incrementally decode and sanitize `bytes` into `out`.
///
/// When `eof` is `false`, any incomplete UTF-8 sequence at the end of `bytes`
/// is left unconsumed and its byte length (`0..=3`) is returned so the caller
/// can prepend those bytes to the next read. When `eof` is `true`, a trailing
/// incomplete sequence is replaced with `U+FFFD` and `0` is returned.
pub(crate) fn sanitize_utf8_chunk(mut bytes: &[u8], eof: bool, out: &mut String) -> usize {
    while !bytes.is_empty() {
        match std::str::from_utf8(bytes) {
            Ok(valid) => {
                push_sanitized_str(valid, out);
                return 0;
            }
            Err(err) => {
                let valid_len = err.valid_up_to();
                if valid_len > 0 {
                    if let Ok(valid) = std::str::from_utf8(&bytes[..valid_len]) {
                        push_sanitized_str(valid, out);
                    }
                }
                match err.error_len() {
                    Some(bad_len) => {
                        out.push('\u{FFFD}');
                        bytes = &bytes[valid_len + bad_len..];
                    }
                    None => {
                        if eof {
                            out.push('\u{FFFD}');
                            return 0;
                        }
                        return bytes.len() - valid_len;
                    }
                }
            }
        }
    }
    0
}

/// Replace non-utf8 / control-ish binary blobs for display.
pub fn sanitize_binary_output(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let _ = sanitize_utf8_chunk(bytes, true, &mut out);
    out
}

/// Execute a command, truncate for the model, and spill full output when needed.
pub async fn execute_shell_with_capture(
    env: Arc<dyn ExecutionEnv>,
    command: &str,
    options: ShellExecOptions,
    max_bytes: Option<usize>,
) -> Result<ShellCaptureResult, String> {
    let max_bytes = max_bytes.unwrap_or(DEFAULT_MAX_BYTES);
    let output = env
        .exec(command, options)
        .await
        .map_err(|e| e.to_string())?;

    let combined = if output.stderr.is_empty() {
        output.stdout
    } else if output.stdout.is_empty() {
        output.stderr
    } else {
        format!("{}\n{}", output.stdout, output.stderr)
    };

    let (text, truncated) = truncate_tail(&combined, max_bytes);
    let mut spill_path = None;
    if truncated {
        let path = env
            .create_temp_dir("loop-shell")
            .await
            .map_err(|e| e.to_string())?
            .join("full-output.txt");
        env.write_file(&path, combined.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        let note = format!(
            "\n\n[output truncated to {}; full output: {}]",
            format_size(max_bytes),
            path.display()
        );
        spill_path = Some(path);
        return Ok(ShellCaptureResult {
            text: text + &note,
            exit_code: output.exit_code,
            spill_path,
            truncated: true,
        });
    }

    Ok(ShellCaptureResult {
        text,
        exit_code: output.exit_code,
        spill_path,
        truncated: output.truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_utf8_chunk_handles_byte_by_byte_multibyte_and_invalid_bytes() {
        let input: Vec<u8> = [
            "héllo € 🦀\n\t\r".as_bytes(),
            &[0x00, 0x07, 0xC2, 0x85, 0xFF],
            &[0xE0, 0x80],
            &[0xED, 0xA0, 0x80],
            &[0xF4, 0x90],
            &[0xF0, 0x20],
            &[0xF0, 0x9F, 0xFF],
            "ok".as_bytes(),
            &[0xF0, 0x9F],
        ]
        .concat();

        let expected: String = String::from_utf8_lossy(&input)
            .chars()
            .map(|c| {
                if c == '\n' || c == '\t' || c == '\r' || !c.is_control() {
                    c
                } else {
                    '\u{FFFD}'
                }
            })
            .collect();
        assert_eq!(sanitize_binary_output(&input), expected);

        // Feed one byte at a time with a 3-byte carry buffer and verify exact parity.
        let mut out = String::new();
        let mut carry = Vec::new();
        for &b in &input {
            carry.push(b);
            let pending = sanitize_utf8_chunk(&carry, false, &mut out);
            assert!(pending <= 3);
            let keep_from = carry.len() - pending;
            carry.drain(..keep_from);
        }
        let pending = sanitize_utf8_chunk(&carry, true, &mut out);
        assert_eq!(pending, 0);
        assert_eq!(out, expected);
    }
}
