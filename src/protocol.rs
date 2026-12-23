//! Wire format between client and server: `[kind u8][len u32 LE][payload]`.

use std::io::{self, Read, Write};

// client -> server
/// argv of the command line (may hold several commands separated by ";").
pub const C_COMMAND: u8 = 1;
pub const C_INPUT: u8 = 3;
pub const C_RESIZE: u8 = 4;
/// Sent first: args [cols, rows, is_tty(0/1), cwd, term, pid, ctx_pane, control(0/1/2),
/// features (-T), utf8(0/1), IDENTIFY_CAPS..., KEY=VALUE...].
pub const C_IDENTIFY: u8 = 5;
/// C_IDENTIFY: what the client understands that a client of an older release does not,
/// as an argument after the fixed ones: this prefix, then words separated by commas
/// (CAP_*). It has no "=", which every server reads as no environment entry and drops,
/// so a server that does not know it treats the client as an older one; no word may
/// have a "=" either.
pub const IDENTIFY_CAPS: &str = "+caps:";
/// The client reads the exit status after a NUL in S_EXIT; an older client prints the
/// whole payload as the message.
pub const CAP_EXIT_STATUS: &str = "exit-status";
/// The client takes S_ATTACHED's three-part form, the terminal's smcup, rmcup and clear
/// written as they are (an empty one is none), and "no-clear" with the clear after a
/// NUL; an older client would write the clear as part of rmcup.
pub const CAP_ATTACH_CLEAR: &str = "attach-clear";
/// The alternate screen and clear a client uses when the server gives none of its
/// terminal's (an older server, a terminal terminfo does not describe, Windows).
pub const USUAL_SMCUP: &str = "\x1b[?1049h";
pub const USUAL_RMCUP: &str = "\x1b[?1049l";
pub const USUAL_CLEAR: &str = "\x1b[H\x1b[2J";
/// A control client keeps reading the connection while its stdout is full: it writes
/// its output to stdout from a queue of its own and acknowledges what it has written
/// (C_ACK, counting S_OUTPUT payload bytes from the first), so the server can hold it
/// to tmux's rules on what has not been written (too far behind: S_DISCARD). A server
/// that knows it sends this as the control client's S_ATTACHED payload; until then,
/// and with an older server, the client writes each frame as it reads it.
pub const CAP_CONTROL_ACK: &str = "control-ack";
/// What a control client that queues its output (CAP_CONTROL_ACK) may have sent to it
/// and not yet written, in S_OUTPUT payload bytes of replies and notifications (%output is
/// not counted): tmux's CONTROL_MAXIMUM_REPLY_BUFFER.
/// Over it the server ends the client as too far behind.
pub const CONTROL_MAX_UNWRITTEN: u64 = 64 << 20;
/// The most %output a control client that queues its output may have sent to it and not
/// yet written. tmux has no such limit (it stops reading the pane, and when a terminal
/// client shows the pane too its buffer grows until the output is 300 s old); this bounds
/// the memory of the client and of the server. Over it a client with pause-after has the
/// pane paused, any other is too far behind.
pub const CONTROL_MAX_OUTPUT_UNWRITTEN: u64 = 32 << 20;
/// Client finished a S_SHELL / S_SUSPEND and is back in raw mode.
pub const C_RESUMED: u8 = 6;
/// Control mode: one command line typed by the client (empty = detach).
pub const C_CONTROL_LINE: u8 = 7;
/// Terminal client: the S_OUTPUT payload bytes it has written to its terminal so far
/// (u64 LE), sent after each flush. A server holds the next frame until the terminal
/// has taken the ones before (tmux defers a redraw while its tty buffer is not empty);
/// a server that does not know it ignores it. A control client sends it for what it has
/// written to its stdout (CAP_CONTROL_ACK).
pub const C_ACK: u8 = 8;
/// A control client that queues its output, on Unix: what has become of its stdout, one
/// byte, STDOUT_WRITING, STDOUT_FULL or STDOUT_STUCK (tmux's server writes to that
/// stdout itself and sees it). A server that does not know it ignores it.
pub const C_STDOUT: u8 = 9;
/// stdout takes what is written (again).
pub const STDOUT_WRITING: u8 = 0;
/// stdout takes no more, with CONTROL_BUFFER_LOW bytes or more of the write buffer left:
/// tmux reads none of the panes the client has output of.
pub const STDOUT_FULL: u8 = 1;
/// stdout takes no more, with less than that left: tmux reads the panes on, and nothing
/// more is moved to the write buffer until stdout takes it.
pub const STDOUT_STUCK: u8 = 2;
/// CONTROL_BUFFER_LOW: the write buffer is filled when no more than this is left of it.
pub const CONTROL_BUFFER_LOW: usize = 512;

// server -> client
pub const S_OUTPUT: u8 = 10;
/// Detach/exit: ends the client. The payload is the message to print, then, for a
/// control client or one that sent CAP_EXIT_STATUS, a NUL and the exit status (decimal;
/// 0 when it is missing). A control client prints no message: the server writes its
/// %exit line before (the message may be CONTROL_WAIT_EXIT).
pub const S_EXIT: u8 = 11;
/// The S_EXIT message that tells a control client to wait for an empty line or the end
/// of its input before it leaves (wait-exit, tmux's control_wait_exit), where the server
/// cannot wait for that line itself: it is exiting. A control client of an older
/// release leaves at once.
pub const CONTROL_WAIT_EXIT: &str = "\x01wait-exit";
/// Command finished: code byte + text. Ends a non-attached client.
pub const S_REPLY: u8 = 12;
/// The client is now attached: enter raw mode and the alternate screen. To a client that
/// sent CAP_ATTACH_CLEAR the payload is "\0smcup\0rmcup\0clear", the sequences to write
/// as they are (an empty one is none), or "no-clear\0clear" (clear-on-attach off: the
/// clear is for detaching). To an older client it is "no-clear", "\0smcup\0rmcup" or
/// empty, for the usual alternate screen.
pub const S_ATTACHED: u8 = 13;
/// Suspend the client (Unix job control).
pub const S_SUSPEND: u8 = 14;
/// Leave raw mode, run this shell command in the client terminal, then send C_RESUMED.
pub const S_SHELL: u8 = 15;
/// Text to print on the client's stdout while it is not attached (e.g. command output before a reply).
pub const S_STDOUT: u8 = 16;
/// detach-client -E: leave and run this command instead; payload "command\0shell".
pub const S_EXEC: u8 = 17;
/// kill-server (Windows): the server is exiting; after the reply, wait until it has closed
/// the connection (its pipe is gone then), so a client started next starts a new server.
pub const S_SHUTDOWN: u8 = 18;
/// Control client that queues its output (CAP_CONTROL_ACK): drop what is queued and not
/// yet written (it counts as written for C_ACK). Sent before "%exit too far behind",
/// as tmux discards the output it holds for such a client (control_discard).
pub const S_DISCARD: u8 = 19;
/// The terminal client's screen sequences as of now, to a client that sent CAP_ATTACH_CLEAR
/// (one of an older release ignores it): "on" or "off" (clear-on-attach, which tmux reads
/// whenever it starts or stops the tty, not when the client attaches), then NUL-separated the
/// terminal's smcup, rmcup, clear and E3, written as they are (an empty one is none). Sent
/// after S_ATTACHED when it cannot say it all (clear-on-attach off), and when the option
/// changes. The client also writes smcup, clear and E3 after stopping the tty for a lock
/// (server_lock_client) from it.
pub const S_SCREEN: u8 = 20;

const MAX_FRAME: usize = 64 << 20;
pub const MAX_CLIENT_FRAME: usize = 1 << 20;
pub const MAX_STDIN_BUFFER: usize = MAX_CLIENT_FRAME / 4 * 3;
pub const STDIN_BUFFER_PREFIX: &str = "\x01stdin64:";

/// Only ASCII base64 enters argv framing; buffer bytes never become arguments.
pub fn encode_stdin_buffer(data: &[u8]) -> String {
    format!("{STDIN_BUFFER_PREFIX}{}", base64_encode(data))
}

/// The stdin buffer in canonical base64 only (as encode_stdin_buffer writes it).
pub fn decode_stdin_buffer(argument: &str) -> Result<Vec<u8>, String> {
    let text = argument.strip_prefix(STDIN_BUFFER_PREFIX).ok_or("invalid stdin buffer encoding")?;
    if text.len() > MAX_CLIENT_FRAME {
        return Err("invalid stdin buffer encoding".into());
    }
    base64_decode(text.as_bytes()).filter(|d| base64_encode(d) == text).ok_or_else(|| "invalid stdin buffer encoding".into())
}

/// Standard base64 with padding (b64_ntop).
pub fn base64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// b64_pton: whitespace is skipped and the input must be whole groups of four, a
/// last group padded with "=" or "==" (whitespace may sit between and after them)
/// and with the bits past the last byte zero; None for anything else.
pub fn base64_decode(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut state) = (0u32, 0u8);
    let mut rest = data.iter();
    let mut pad = false;
    for &b in rest.by_ref() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => {
                pad = true;
                break;
            }
            b if b.is_ascii_whitespace() => continue,
            _ => return None,
        };
        acc = acc << 6 | v as u32;
        state = (state + 1) % 4;
        if state == 0 {
            out.extend_from_slice(&[(acc >> 16) as u8, (acc >> 8) as u8, acc as u8]);
            acc = 0;
        }
    }
    if !pad {
        // ended on a byte boundary
        return (state == 0).then_some(out);
    }
    let mut rest = rest.copied().filter(|b| !b.is_ascii_whitespace());
    match state {
        // one byte of data needs a second "="
        2 if rest.next() == Some(b'=') => {}
        3 => {}
        _ => return None,
    }
    if rest.next().is_some() {
        return None;
    }
    // the bits that slop past the last whole byte are zero
    let slop = if state == 2 { 4 } else { 2 };
    if acc & ((1 << slop) - 1) != 0 {
        return None;
    }
    let bytes = (acc >> slop).to_be_bytes();
    out.extend_from_slice(&bytes[4 - (state as usize - 1)..]);
    Some(out)
}

pub fn frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(5 + payload.len());
    buf.push(kind);
    buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    buf.extend_from_slice(payload);
    buf
}

pub fn write_frame(w: &mut impl Write, kind: u8, payload: &[u8]) -> io::Result<()> {
    w.write_all(&frame(kind, payload))?;
    w.flush()
}

pub fn read_frame(r: &mut impl Read) -> io::Result<(u8, Vec<u8>)> {
    read_frame_checked(r, |_, _| Ok(()))
}

/// Validate a header (including peer authorization) before allocating its body.
pub fn read_frame_checked(r: &mut impl Read, check: impl FnOnce(u8, usize) -> io::Result<()>) -> io::Result<(u8, Vec<u8>)> {
    let mut hdr = [0u8; 5];
    r.read_exact(&mut hdr)?;
    let len = u32::from_le_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
    if len > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
    }
    check(hdr[0], len)?;
    let mut payload = vec![0; len];
    r.read_exact(&mut payload)?;
    Ok((hdr[0], payload))
}

/// Each argument is NUL-terminated so empty arguments survive the round trip.
pub fn encode_args(args: &[String]) -> Vec<u8> {
    let mut out = Vec::new();
    for a in args {
        out.extend_from_slice(a.as_bytes());
        out.push(0);
    }
    out
}

pub fn decode_args(p: &[u8]) -> Vec<String> {
    let mut parts: Vec<String> = String::from_utf8_lossy(p).split('\0').map(String::from).collect();
    parts.pop();
    parts
}

pub fn encode_size(cols: u16, rows: u16) -> Vec<u8> {
    let mut v = cols.to_le_bytes().to_vec();
    v.extend_from_slice(&rows.to_le_bytes());
    v
}

pub fn decode_size(p: &[u8]) -> Option<(u16, u16)> {
    if p.len() < 4 {
        return None;
    }
    Some((u16::from_le_bytes([p[0], p[1]]), u16::from_le_bytes([p[2], p[3]])))
}

pub fn encode_reply(code: u8, text: &str) -> Vec<u8> {
    let mut v = vec![code];
    v.extend_from_slice(text.as_bytes());
    v
}

pub fn decode_reply(p: &[u8]) -> (u8, String) {
    match p.split_first() {
        Some((code, rest)) => (*code, String::from_utf8_lossy(rest).into_owned()),
        None => (1, String::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_roundtrip() {
        let a = vec!["send-keys".to_string(), String::new(), "한글 x".to_string()];
        assert_eq!(decode_args(&encode_args(&a)), a);
        assert!(decode_args(&encode_args(&[])).is_empty());
    }

    #[test]
    fn stdin_buffers_preserve_bytes_without_changing_commands() {
        for size in [0, 1, 2, 3, 255, 256, 257] {
            let data: Vec<u8> = (0..size).map(|i| i as u8).collect();
            let argv = vec!["load-buffer".into(), encode_stdin_buffer(&data)];
            let decoded = decode_args(&encode_args(&argv));
            assert_eq!(decoded, argv);
            assert_eq!(crate::cmdparse::split_commands(&decoded).len(), 1);
            assert_eq!(decode_stdin_buffer(&decoded[1]).unwrap(), data);
        }
    }

    #[test]
    fn stdin_buffers_reject_malformed_base64() {
        for invalid in ["A", "====", "AA=A", "AA==AAAA", "AB==", "AAB=", "AA\n=", "____", "éé"] {
            assert!(decode_stdin_buffer(&format!("{STDIN_BUFFER_PREFIX}{invalid}")).is_err(), "{invalid:?}");
        }
        assert!(decode_stdin_buffer("\x01stdin:legacy").is_err());
    }

    #[test]
    fn frame_roundtrip() {
        let f = frame(S_OUTPUT, b"hello");
        let (k, p) = read_frame(&mut &f[..]).unwrap();
        assert_eq!((k, p.as_slice()), (S_OUTPUT, &b"hello"[..]));
    }

    #[test]
    fn rejected_header_does_not_read_body() {
        let mut bytes = &frame(C_IDENTIFY, b"private")[..];
        let error = read_frame_checked(&mut bytes, |_, _| Err(io::ErrorKind::PermissionDenied.into())).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(bytes, b"private");
    }
}
