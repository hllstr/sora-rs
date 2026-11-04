// tests/stress_m5.rs
// Empirical stress testing and differential oracle suite for Milestone 5 I/O optimizations.
// STRICT: Zero emojis, English only, genuine test implementations.

use sora_on_rust::store::reader::{
    contains_ignore_case, read_lines_reverse, read_lines_reverse_with_chunk_size,
};
use sora_on_rust::store::{JsonlStore, MessageStore, calculate_disk_usage};

use std::io::Cursor;
use std::ops::ControlFlow;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn test_read_lines_reverse_empty_and_single_byte() {
    let test_cases: Vec<&[u8]> = vec![
        b"",
        b"\n",
        b"\r\n",
        b"\n\n",
        b"\r\n\r\n",
        b"x",
        b"x\n",
        b"x\r\n",
        b"\nx",
        b"\r\nx",
    ];

    for data in test_cases {
        let text = match std::str::from_utf8(data) {
            Ok(s) => s,
            Err(_) => continue,
        };
        let expected: Vec<&str> = text.lines().rev().collect();

        for chunk_size in [1, 2, 3, 4, 7, 16, 64, 1024, 65536] {
            let mut cursor = Cursor::new(data);
            let mut actual = Vec::new();
            read_lines_reverse_with_chunk_size(
                &mut cursor,
                data.len() as u64,
                chunk_size,
                |line| {
                    actual.push(line.to_string());
                    ControlFlow::Continue(())
                },
            )
            .unwrap();

            assert_eq!(
                actual, expected,
                "Mismatch for {:?} with chunk size {}",
                text, chunk_size
            );
        }
    }
}

#[test]
fn test_read_lines_reverse_crlf_and_lf_boundaries() {
    let corpus = [
        "First line\r\nSecond line\r\nThird line\r\n",
        "First line\nSecond line\r\nThird line\n",
        "First line\r\nSecond line\nThird line",
        "\r\n\r\n\r\n",
        "\n\n\n",
        "alpha\r\n\r\nbeta\n\ngamma\r\n",
        "line 1\r\n\r\n\r\nline 2\n\nline 3\r\n",
        "single CRLF line without trailing\r\nsecond",
    ];

    for text in corpus {
        let expected: Vec<&str> = text.lines().rev().collect();
        let bytes = text.as_bytes();

        for chunk_size in [1, 2, 3, 5, 7, 8, 15, 16, 31, 32, 63, 64, 128, 65536] {
            let mut cursor = Cursor::new(bytes);
            let mut actual = Vec::new();
            read_lines_reverse_with_chunk_size(
                &mut cursor,
                bytes.len() as u64,
                chunk_size,
                |line| {
                    actual.push(line.to_string());
                    ControlFlow::Continue(())
                },
            )
            .unwrap();

            assert_eq!(
                actual, expected,
                "Failed CRLF/LF test for text {:?} with chunk size {}",
                text, chunk_size
            );
        }
    }
}

#[test]
fn test_read_lines_reverse_multibyte_utf8_split_across_chunks() {
    // UTF-8 test string with 2-byte, 3-byte, and 4-byte code points
    let multibyte_text = "English prefix αβγδε Greek\n\
                          CJK 漢字 日本語 한국어 characters\n\
                          Math symbols ∑ ∫ ∏ √ ∞ ≠ ≤ ≥\n\
                          Astral symbols 𝄞 𠜎 𠀀 𠀁 𠀂 𠀃\n\
                          Mixed trailing line without newline αβγ 漢字 𝄞";

    let expected: Vec<&str> = multibyte_text.lines().rev().collect();
    let bytes = multibyte_text.as_bytes();

    // Test across every chunk size from 1 to 64 to force multibyte code points
    // to split at every possible byte boundary.
    for chunk_size in 1..=64 {
        let mut cursor = Cursor::new(bytes);
        let mut actual = Vec::new();
        read_lines_reverse_with_chunk_size(&mut cursor, bytes.len() as u64, chunk_size, |line| {
            actual.push(line.to_string());
            ControlFlow::Continue(())
        })
        .unwrap();

        assert_eq!(
            actual, expected,
            "Failed multibyte UTF-8 boundary test at chunk size {}",
            chunk_size
        );

        // Ensure no Unicode replacement characters (U+FFFD) were generated
        for line in &actual {
            assert!(
                !line.contains('\u{FFFD}'),
                "Found replacement character in line: {:?}",
                line
            );
        }
    }
}

#[test]
fn test_read_lines_reverse_gigantic_lines() {
    // Construct lines around and exceeding 64KB chunk size:
    // exactly 64KB - 1, 64KB, 64KB + 1, 128KB, 256KB
    let sz_under = "U".repeat(65535);
    let sz_exact = "E".repeat(65536);
    let sz_over = "O".repeat(65537);
    let sz_128k = "X".repeat(131072);
    let sz_256k = "Y".repeat(262144);

    let doc = format!(
        "Short Header\n{}\nMiddle\n{}\n{}\n{}\n{}\nShort Footer\n",
        sz_under, sz_exact, sz_over, sz_128k, sz_256k
    );

    let expected: Vec<&str> = doc.lines().rev().collect();
    let bytes = doc.as_bytes();

    let mut cursor = Cursor::new(bytes);
    let mut actual = Vec::new();

    // Test default reverse reading (64KB chunks)
    read_lines_reverse(&mut cursor, bytes.len() as u64, |line| {
        actual.push(line.to_string());
        ControlFlow::Continue(())
    })
    .unwrap();

    assert_eq!(actual.len(), expected.len());
    for (i, (act, exp)) in actual.iter().zip(expected.iter()).enumerate() {
        assert_eq!(act.len(), exp.len(), "Length mismatch at index {}", i);
        assert_eq!(act, exp, "Content mismatch at index {}", i);
    }
}

#[test]
fn test_read_lines_reverse_differential_random_fuzzing() {
    // Seeded pseudo-random generation for deterministic fuzzing reproducibility
    let mut state: u64 = 0xDEADBEEFCAFE1234;
    let mut next_u32 = || -> u32 {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        (state >> 32) as u32
    };

    let sample_chars: Vec<char> =
        "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 \tαβγδε漢字"
            .chars()
            .collect();

    for iteration in 0..300 {
        let num_lines = (next_u32() % 25) as usize;
        let mut text = String::new();

        for _ in 0..num_lines {
            let line_len = (next_u32() % 300) as usize;
            for _ in 0..line_len {
                let idx = (next_u32() as usize) % sample_chars.len();
                text.push(sample_chars[idx]);
            }
            match next_u32() % 3 {
                0 => text.push('\n'),
                1 => text.push_str("\r\n"),
                _ => {} // sometimes no newline
            }
        }

        let expected: Vec<&str> = text.lines().rev().collect();
        let bytes = text.as_bytes();

        let chunk_size = ((next_u32() % 127) + 1) as usize;
        let mut cursor = Cursor::new(bytes);
        let mut actual = Vec::new();

        read_lines_reverse_with_chunk_size(&mut cursor, bytes.len() as u64, chunk_size, |line| {
            actual.push(line.to_string());
            ControlFlow::Continue(())
        })
        .unwrap();

        assert_eq!(
            actual, expected,
            "Fuzz differential mismatch on iteration {} (chunk_size: {})",
            iteration, chunk_size
        );
    }
}

#[test]
fn test_contains_ignore_case_comprehensive() {
    // Pure ASCII cases
    assert!(contains_ignore_case("Hello World", "hello"));
    assert!(contains_ignore_case("Hello World", "WORLD"));
    assert!(contains_ignore_case("Hello World", "lo wo"));
    assert!(contains_ignore_case("Hello World", ""));
    assert!(contains_ignore_case("", ""));
    assert!(!contains_ignore_case("", "a"));
    assert!(!contains_ignore_case(
        "Short",
        "Longer Needle Than Haystack"
    ));
    assert!(!contains_ignore_case("abc", "abd"));

    // Case boundaries
    assert!(contains_ignore_case("aBcDeFg", "bcdef"));
    assert!(contains_ignore_case("TESTING 123", "123"));

    // Unicode cases
    assert!(contains_ignore_case("Grüße aus Berlin", "grüße"));
    assert!(contains_ignore_case("Grüße aus Berlin", "GRÜßE"));
    assert!(contains_ignore_case("café au lait", "CAFÉ"));

    assert!(contains_ignore_case("Москва Россия", "москва"));
    assert!(!contains_ignore_case("Москва", "Киев"));
}

#[tokio::test]
async fn test_jsonl_store_search_ordering_and_limits() {
    let temp_dir =
        std::env::temp_dir().join(format!("sora_stress_search_{}", rand::random::<u32>()));
    let temp_file = temp_dir.join("messages.jsonl");
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let total_messages = 50usize;
    let mut lines = Vec::new();
    for i in 1..=total_messages {
        let msg = format!(
            r#"{{"id":"ID_{:04}","chat":"chat_general@s.whatsapp.net","sender":"user@s.whatsapp.net","push_name":"Tester","timestamp":{},"message_type":"text","text":"Report item {:04} status update"}}"#,
            i,
            1_700_000_000 + i as i64,
            i
        );
        lines.push(msg);
    }

    let file_content = lines.join("\n") + "\n";
    tokio::fs::write(&temp_file, file_content).await.unwrap();

    let store = JsonlStore::new(&temp_file);

    // Limit = 1: must return ID_0050 (the latest)
    let res_1 = store.search("Report item", None, 1).await.unwrap();
    assert_eq!(res_1.len(), 1);
    assert_eq!(res_1[0].id, "ID_0050");

    // Limit = 5: must return ID_0050, ID_0049, ID_0048, ID_0047, ID_0046
    let res_5 = store.search("Report item", None, 5).await.unwrap();
    assert_eq!(res_5.len(), 5);
    assert_eq!(res_5[0].id, "ID_0050");
    assert_eq!(res_5[1].id, "ID_0049");
    assert_eq!(res_5[2].id, "ID_0048");
    assert_eq!(res_5[3].id, "ID_0047");
    assert_eq!(res_5[4].id, "ID_0046");

    // Limit = 20: must return ID_0050 down to ID_0031 in reverse order
    let res_20 = store.search("Report item", None, 20).await.unwrap();
    assert_eq!(res_20.len(), 20);
    for (idx, item) in res_20.iter().enumerate() {
        let expected_num = 50 - idx;
        let expected_id = format!("ID_{:04}", expected_num);
        assert_eq!(item.id, expected_id, "Order mismatch at index {}", idx);
    }

    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[test]
fn test_read_lines_reverse_early_termination_does_not_scan_earlier_chunks() {
    // Generate a 1MB file with 10,000 lines
    let mut large_doc = String::new();
    for i in 0..10_000 {
        large_doc.push_str(&format!(
            "Line number {:06} padding content to fill space\n",
            i
        ));
    }

    let bytes = large_doc.as_bytes();
    let mut cursor = Cursor::new(bytes);
    let lines_scanned = Arc::new(AtomicUsize::new(0));
    let scanned_clone = lines_scanned.clone();

    // Request limit of 3 lines
    read_lines_reverse(&mut cursor, bytes.len() as u64, move |_line| {
        let count = scanned_clone.fetch_add(1, Ordering::SeqCst);
        if count + 1 >= 3 {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    })
    .unwrap();

    // Verify it terminated after exactly 3 callbacks, not scanning 10,000 lines
    assert_eq!(lines_scanned.load(Ordering::SeqCst), 3);
}

#[test]
fn test_calculate_disk_usage_vs_ground_truth() {
    let temp_dir = std::env::temp_dir().join(format!("sora_disk_stress_{}", rand::random::<u32>()));
    let store_file = temp_dir.join("messages.jsonl");
    let media_dir = temp_dir.join("media");
    std::fs::create_dir_all(&media_dir).unwrap();

    let scenarios = [
        ("empty", ""),
        ("single_no_nl", "single line without newline"),
        ("single_with_nl", "single line with newline\n"),
        ("five_lf", "1\n2\n3\n4\n5\n"),
        ("five_crlf", "1\r\n2\r\n3\r\n4\r\n5\r\n"),
        ("trailing_empty", "line 1\nline 2\n\n"),
    ];

    for (name, content) in scenarios {
        std::fs::write(&store_file, content).unwrap();
        let usage = calculate_disk_usage(&store_file, &media_dir);

        let ground_truth_nl_count = content.as_bytes().iter().filter(|&&b| b == b'\n').count();
        assert_eq!(
            usage.messages_count, ground_truth_nl_count,
            "Newline count mismatch in scenario {}",
            name
        );
        assert_eq!(
            usage.messages_file_size,
            content.len() as u64,
            "File size mismatch in scenario {}",
            name
        );
    }

    // Stress test with 10,000 lines (>200KB, multiple 64KB blocks)
    let mut big_content = String::new();
    for i in 0..10_000 {
        big_content.push_str(&format!("Message line {:05} with sample text data\n", i));
    }
    std::fs::write(&store_file, &big_content).unwrap();
    let usage = calculate_disk_usage(&store_file, &media_dir);
    assert_eq!(usage.messages_count, 10_000);
    assert_eq!(usage.messages_file_size, big_content.len() as u64);

    let _ = std::fs::remove_dir_all(&temp_dir);
}
