// src/store/reader.rs
// Bounded reverse 64KB chunk reader and zero-allocation case-insensitive search.
// STRICT: Zero emojis, English only, genuine implementation.

use std::io::{Read, Seek, SeekFrom};
use std::ops::ControlFlow;

pub const CHUNK_SIZE: usize = 65536;

/// Reads lines backwards from a file in 64KB chunks without loading the whole file into memory.
/// Calls `on_line` with each line slice in reverse order.
/// Stops immediately if `on_line` returns `ControlFlow::Break(())`.
pub fn read_lines_reverse<R, F>(reader: &mut R, file_len: u64, on_line: F) -> std::io::Result<()>
where
    R: Read + Seek,
    F: FnMut(&str) -> ControlFlow<()>,
{
    read_lines_reverse_with_chunk_size(reader, file_len, CHUNK_SIZE, on_line)
}

/// Helper that reads lines backwards with a configurable chunk size.
pub fn read_lines_reverse_with_chunk_size<R, F>(
    reader: &mut R,
    file_len: u64,
    chunk_size: usize,
    mut on_line: F,
) -> std::io::Result<()>
where
    R: Read + Seek,
    F: FnMut(&str) -> ControlFlow<()>,
{
    if file_len == 0 {
        return Ok(());
    }

    let mut cursor = file_len;
    let mut chunk_buf = vec![0u8; chunk_size];
    let mut carry: Vec<u8> = Vec::new();
    let mut is_file_end = true;

    while cursor > 0 {
        let read_size = (cursor as usize).min(chunk_size);
        cursor -= read_size as u64;

        reader.seek(SeekFrom::Start(cursor))?;
        reader.read_exact(&mut chunk_buf[..read_size])?;
        let chunk = &chunk_buf[..read_size];

        let mut end_pos = read_size;
        if is_file_end {
            is_file_end = false;
            if end_pos > 0 && chunk[end_pos - 1] == b'\n' {
                end_pos -= 1;
                if end_pos > 0 && chunk[end_pos - 1] == b'\r' {
                    end_pos -= 1;
                }
            }
        }

        let mut cur = end_pos;
        while let Some(nl) = chunk[..cur].iter().rposition(|&b| b == b'\n') {
            let line_slice = &chunk[nl + 1..cur];
            let mut line_bytes_vec;
            let line_bytes = if !carry.is_empty() {
                line_bytes_vec = Vec::with_capacity(line_slice.len() + carry.len());
                line_bytes_vec.extend_from_slice(line_slice);
                line_bytes_vec.extend_from_slice(&carry);
                carry.clear();
                line_bytes_vec.as_slice()
            } else {
                line_slice
            };

            let trimmed_bytes = if line_bytes.ends_with(b"\r") {
                &line_bytes[..line_bytes.len() - 1]
            } else {
                line_bytes
            };

            let lossy_holder;
            let line_str = match std::str::from_utf8(trimmed_bytes) {
                Ok(s) => s,
                Err(_) => {
                    lossy_holder = String::from_utf8_lossy(trimmed_bytes);
                    lossy_holder.as_ref()
                }
            };

            if on_line(line_str).is_break() {
                return Ok(());
            }

            cur = nl;
        }

        let leftover = &chunk[..cur];
        if cursor == 0 {
            let mut first_line_vec;
            let first_line_bytes = if !carry.is_empty() {
                first_line_vec = Vec::with_capacity(leftover.len() + carry.len());
                first_line_vec.extend_from_slice(leftover);
                first_line_vec.extend_from_slice(&carry);
                carry.clear();
                first_line_vec.as_slice()
            } else {
                leftover
            };

            let trimmed_bytes = if first_line_bytes.ends_with(b"\r") {
                &first_line_bytes[..first_line_bytes.len() - 1]
            } else {
                first_line_bytes
            };

            let lossy_holder;
            let line_str = match std::str::from_utf8(trimmed_bytes) {
                Ok(s) => s,
                Err(_) => {
                    lossy_holder = String::from_utf8_lossy(trimmed_bytes);
                    lossy_holder.as_ref()
                }
            };

            if on_line(line_str).is_break() {
                return Ok(());
            }
        } else {
            let mut new_carry = Vec::with_capacity(leftover.len() + carry.len());
            new_carry.extend_from_slice(leftover);
            new_carry.extend_from_slice(&carry);
            carry = new_carry;
        }
    }

    Ok(())
}

/// Zero-allocation case-insensitive ASCII substring search.
/// Falls back to lowercase matching only when non-ASCII bytes are present.
pub fn contains_ignore_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.len() < needle.len() {
        return false;
    }

    if needle.is_ascii() && haystack.is_ascii() {
        let needle_bytes = needle.as_bytes();
        haystack
            .as_bytes()
            .windows(needle_bytes.len())
            .any(|w| w.eq_ignore_ascii_case(needle_bytes))
    } else {
        haystack.to_lowercase().contains(&needle.to_lowercase())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn test_read_lines_reverse_empty() {
        let mut cursor = Cursor::new(b"");
        let mut lines = Vec::new();
        read_lines_reverse(&mut cursor, 0, |line| {
            lines.push(line.to_string());
            ControlFlow::Continue(())
        })
        .unwrap();
        assert!(lines.is_empty());
    }

    #[test]
    fn test_read_lines_reverse_single_line_with_newline() {
        let data = b"Hello, world!\n";
        let mut cursor = Cursor::new(data);
        let mut lines = Vec::new();
        read_lines_reverse(&mut cursor, data.len() as u64, |line| {
            lines.push(line.to_string());
            ControlFlow::Continue(())
        })
        .unwrap();
        assert_eq!(lines, vec!["Hello, world!"]);
    }

    #[test]
    fn test_read_lines_reverse_single_line_without_newline() {
        let data = b"Hello, world!";
        let mut cursor = Cursor::new(data);
        let mut lines = Vec::new();
        read_lines_reverse(&mut cursor, data.len() as u64, |line| {
            lines.push(line.to_string());
            ControlFlow::Continue(())
        })
        .unwrap();
        assert_eq!(lines, vec!["Hello, world!"]);
    }

    #[test]
    fn test_read_lines_reverse_multi_line_with_and_without_trailing_newline() {
        let with_trailing = b"Line 1\nLine 2\nLine 3\n";
        let mut cursor = Cursor::new(with_trailing);
        let mut lines = Vec::new();
        read_lines_reverse(&mut cursor, with_trailing.len() as u64, |line| {
            lines.push(line.to_string());
            ControlFlow::Continue(())
        })
        .unwrap();
        assert_eq!(lines, vec!["Line 3", "Line 2", "Line 1"]);

        let without_trailing = b"Line 1\nLine 2\nLine 3";
        let mut cursor = Cursor::new(without_trailing);
        let mut lines2 = Vec::new();
        read_lines_reverse(&mut cursor, without_trailing.len() as u64, |line| {
            lines2.push(line.to_string());
            ControlFlow::Continue(())
        })
        .unwrap();
        assert_eq!(lines2, vec!["Line 3", "Line 2", "Line 1"]);
    }

    #[test]
    fn test_read_lines_reverse_crlf() {
        let data = b"Line 1\r\nLine 2\r\nLine 3\r\n";
        let mut cursor = Cursor::new(data);
        let mut lines = Vec::new();
        read_lines_reverse(&mut cursor, data.len() as u64, |line| {
            lines.push(line.to_string());
            ControlFlow::Continue(())
        })
        .unwrap();
        assert_eq!(lines, vec!["Line 3", "Line 2", "Line 1"]);
    }

    #[test]
    fn test_read_lines_reverse_early_termination() {
        let data = b"Line 1\nLine 2\nLine 3\nLine 4\nLine 5\n";
        let mut cursor = Cursor::new(data);
        let mut lines = Vec::new();
        read_lines_reverse(&mut cursor, data.len() as u64, |line| {
            lines.push(line.to_string());
            if lines.len() >= 2 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .unwrap();
        assert_eq!(lines, vec!["Line 5", "Line 4"]);
    }

    #[test]
    fn test_read_lines_reverse_various_chunk_sizes() {
        let content = "alpha\nbeta\ngamma\ndelta\nepsilon\nzeta\n";
        let expected: Vec<&str> = content.lines().rev().collect();

        for chunk_size in [1, 2, 3, 5, 7, 11, 16, 32, 64, 128] {
            let mut cursor = Cursor::new(content.as_bytes());
            let mut actual = Vec::new();
            read_lines_reverse_with_chunk_size(
                &mut cursor,
                content.len() as u64,
                chunk_size,
                |line| {
                    actual.push(line.to_string());
                    ControlFlow::Continue(())
                },
            )
            .unwrap();
            assert_eq!(actual, expected, "Failed with chunk size {}", chunk_size);
        }
    }

    #[test]
    fn test_read_lines_reverse_large_lines_exceeding_chunk_size() {
        // Line exceeding 64KB chunk size
        let large_line_1 = "A".repeat(70_000);
        let large_line_2 = "B".repeat(80_000);
        let data = format!("{}\n{}\n", large_line_1, large_line_2);

        let mut cursor = Cursor::new(data.as_bytes());
        let mut lines = Vec::new();
        read_lines_reverse(&mut cursor, data.len() as u64, |line| {
            lines.push(line.to_string());
            ControlFlow::Continue(())
        })
        .unwrap();

        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], large_line_2);
        assert_eq!(lines[1], large_line_1);
    }

    #[test]
    fn test_contains_ignore_case() {
        assert!(contains_ignore_case("Hello World", "world"));
        assert!(contains_ignore_case("Hello World", "HELLO"));
        assert!(contains_ignore_case("Hello World", ""));
        assert!(contains_ignore_case("", ""));
        assert!(!contains_ignore_case("Hello", "world"));
        assert!(!contains_ignore_case("Hello", "Hello World"));

        // Unicode fallback
        assert!(contains_ignore_case("Grüße aus Berlin", "grüße"));
        assert!(!contains_ignore_case("Grüße aus Berlin", "münchen"));
    }
}
