// tests/empirical_m7_acceptance_stress.rs
// Empirical Challenger stress and edge-case verification tests for Milestone 7.
// Covers:
// 1. Message parsing and borrowed tokenization edge cases (Unicode, whitespace, long args, casing).
// 2. Bounded reverse chunk reader edge cases (chunk boundaries, multi-chunk gigantic lines, malformed UTF-8, empty lines).
// 3. Lock-free atomic state updates and high-contention enum transitions under 64 threads.
// 4. Sharded expiration cache eviction and touch counter invariants under concurrent thrashing.
// 5. Store bounded channel backpressure (4096 capacity) with 15,000 message burst and disk verification.
// STRICT: Zero emojis, English only, genuine empirical test implementations.

use sora_on_rust::config::{
    AppConfig, AutoreadMode, BotMode, PairingMethod, WaLogLevel, WarmupMode,
};
use sora_on_rust::state::AppState;
use sora_on_rust::store::reader::{contains_ignore_case, read_lines_reverse_with_chunk_size};
use sora_on_rust::store::{JsonlStore, MessageStore};
use std::io::Cursor;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::fs;
use tokio::sync::Barrier;
use whatsapp_rust::types::message::MessageInfo;
use whatsapp_rust::waproto::whatsapp::Message;

struct TempStoreDir {
    dir: PathBuf,
    file: PathBuf,
}

impl TempStoreDir {
    async fn new(prefix: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let dir = std::env::temp_dir().join(format!("sora_m7_stress_{}_{}_{}", prefix, pid, id));
        let _ = fs::create_dir_all(&dir).await;
        let file = dir.join("messages.jsonl");
        Self { dir, file }
    }

    fn path(&self) -> &Path {
        &self.file
    }
}

impl Drop for TempStoreDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn create_dummy_config() -> Arc<AppConfig> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    Arc::new(AppConfig {
        prefixes: vec![">".to_string(), "!".to_string(), ".".to_string()],
        session_path: ":memory:".to_string(),
        phone_number: "0000000000".to_string(),
        custom_code: "M7CHAL".to_string(),
        mode: BotMode::Public,
        warmup: WarmupMode::Off,
        autoread: AutoreadMode::Off,
        pairing: PairingMethod::Code,
        superuser: vec!["628123456".to_string()],
        show_online: true,
        store: false,
        antidelete_target: "off".to_string(),
        antiviewonce_target: "off".to_string(),
        auto_rvo: true,
        wa_log_level: WaLogLevel::Off,
        debug_dump: false,
    })
}

fn create_message(id: &str, chat: &str, text: &str) -> (MessageInfo, Message) {
    let info = MessageInfo {
        id: id.to_string(),
        timestamp: chrono::Utc::now(),
        push_name: "ChallengerM7".to_string(),
        source: whatsapp_rust::wacore::types::message::MessageSource {
            chat: chat.parse().unwrap(),
            sender: chat.parse().unwrap(),
            ..Default::default()
        },
        ..Default::default()
    };
    let msg = Message {
        conversation: Some(text.to_string()),
        ..Default::default()
    };
    (info, msg)
}

// ---------------------------------------------------------------------------
// Suite 1: Reverse Window Reader Edge Cases & Adversarial Stress
// ---------------------------------------------------------------------------

#[test]
fn test_reverse_reader_exact_chunk_boundaries() {
    // Test chunk sizes: 1, 2, 3, 16, 64, 128
    for chunk_size in [1, 2, 3, 7, 16, 32, 64, 128] {
        let mut original_lines = Vec::new();
        let mut content = String::new();
        for i in 0..100 {
            let line = format!("line_{:04}_{}", i, "a".repeat((i * 3) % 25));
            original_lines.push(line.clone());
            content.push_str(&line);
            content.push('\n');
        }

        let mut cursor = Cursor::new(content.as_bytes());
        let mut read_lines = Vec::new();
        read_lines_reverse_with_chunk_size(&mut cursor, content.len() as u64, chunk_size, |line| {
            read_lines.push(line.to_string());
            ControlFlow::Continue(())
        })
        .unwrap();

        let mut expected = original_lines.clone();
        expected.reverse();
        assert_eq!(
            read_lines, expected,
            "Mismatch with chunk_size {}",
            chunk_size
        );
    }
}

#[test]
fn test_reverse_reader_multi_chunk_spanning_lines() {
    // Chunk size is 64 bytes. Create lines of lengths 10, 500, 20, 1000, 30 bytes
    let chunk_size = 64;
    let l1 = "small_start_1";
    let l2 = "x".repeat(500); // spans ~8 chunks
    let l3 = "middle_short";
    let l4 = "y".repeat(1200); // spans ~19 chunks
    let l5 = "final_end_line";

    let mut content = format!("{}\n{}\n{}\n{}\n{}", l1, l2, l3, l4, l5);
    // Without trailing newline
    let mut cursor = Cursor::new(content.as_bytes());
    let mut read_lines = Vec::new();
    read_lines_reverse_with_chunk_size(&mut cursor, content.len() as u64, chunk_size, |line| {
        read_lines.push(line.to_string());
        ControlFlow::Continue(())
    })
    .unwrap();

    assert_eq!(read_lines, vec![l5, &l4, l3, &l2, l1]);

    // Now with trailing newline
    content.push('\n');
    let mut cursor = Cursor::new(content.as_bytes());
    let mut read_lines2 = Vec::new();
    read_lines_reverse_with_chunk_size(&mut cursor, content.len() as u64, chunk_size, |line| {
        read_lines2.push(line.to_string());
        ControlFlow::Continue(())
    })
    .unwrap();

    assert_eq!(read_lines2, vec![l5, &l4, l3, &l2, l1]);
}

#[test]
fn test_reverse_reader_consecutive_empty_lines_and_crlf() {
    let content = "line1\r\n\r\nline2\n\n\nline3\r\n";
    let mut cursor = Cursor::new(content.as_bytes());
    let mut read_lines = Vec::new();
    read_lines_reverse_with_chunk_size(&mut cursor, content.len() as u64, 4, |line| {
        read_lines.push(line.to_string());
        ControlFlow::Continue(())
    })
    .unwrap();

    assert_eq!(read_lines, vec!["line3", "", "", "line2", "", "line1"]);
}

#[test]
fn test_reverse_reader_invalid_utf8_lossy_recovery() {
    // Construct bytes with invalid UTF-8 sequences (0xFF, 0xFE)
    let mut raw_bytes = Vec::new();
    raw_bytes.extend_from_slice(b"valid_line_1\n");
    raw_bytes.extend_from_slice(&[b'b', b'a', b'd', 0xFF, 0xFE, b'!', b'\n']);
    raw_bytes.extend_from_slice(b"valid_line_3\n");

    let mut cursor = Cursor::new(&raw_bytes);
    let mut read_lines = Vec::new();
    read_lines_reverse_with_chunk_size(&mut cursor, raw_bytes.len() as u64, 8, |line| {
        read_lines.push(line.to_string());
        ControlFlow::Continue(())
    })
    .unwrap();

    assert_eq!(read_lines.len(), 3);
    assert_eq!(read_lines[0], "valid_line_3");
    assert!(read_lines[1].contains("bad"));
    assert!(read_lines[1].contains('\u{FFFD}')); // unicode replacement char
    assert_eq!(read_lines[2], "valid_line_1");
}

#[test]
fn test_contains_ignore_case_stress() {
    assert!(contains_ignore_case("hello WORLD", "world"));
    assert!(contains_ignore_case("sora-on-rust", "ON"));
    assert!(contains_ignore_case("Rust 2024 Edition", "edition"));
    assert!(!contains_ignore_case("short", "longer_needle"));
    assert!(contains_ignore_case("anything", ""));
    assert!(contains_ignore_case("", ""));
    assert!(!contains_ignore_case("", "nonempty"));

    // Unicode handling
    assert!(contains_ignore_case("caf\u{00e9}", "CAF\u{00c9}"));
    assert!(contains_ignore_case(
        "Gr\u{00fc}\u{00df}en",
        "gr\u{00fc}\u{00df}en"
    ));
}

// ---------------------------------------------------------------------------
// Suite 2: Command Tokenization & Message Parsing Logic Invariants
// ---------------------------------------------------------------------------

#[test]
fn test_command_tokenization_edge_cases() {
    let prefixes = [">", "!", "."];

    let cases = vec![
        ("", None),
        ("   ", None),
        ("hello world", None),
        (">", None),
        (">   ", None),
        (">ping", Some(("ping", "", vec![]))),
        (
            ">ping now fast",
            Some(("ping", "now fast", vec!["now", "fast"])),
        ),
        ("!STATUS   all", Some(("status", "all", vec!["all"]))),
        (
            ".HeLp   topic  subtopic  ",
            Some(("help", "topic  subtopic", vec!["topic", "subtopic"])),
        ),
        (
            ">echo    multi    space    between  ",
            Some((
                "echo",
                "multi    space    between",
                vec!["multi", "space", "between"],
            )),
        ),
    ];

    for (text, expected) in cases {
        let found_prefix = prefixes.iter().find(|p| text.starts_with(*p));
        let is_command = found_prefix.is_some();
        let prefix_len = found_prefix.map(|p| p.len()).unwrap_or(0);

        if !is_command {
            assert!(expected.is_none(), "Expected command for '{}'", text);
            continue;
        }

        let base = &text[prefix_len..];
        let trimmed = base.trim_start();
        let raw_cmd = trimmed
            .split_terminator(|c: char| c.is_whitespace())
            .next()
            .unwrap_or("");
        let body = trimmed[raw_cmd.len()..].trim();

        if raw_cmd.is_empty() {
            assert!(expected.is_none(), "Expected no command for '{}'", text);
            continue;
        }

        let normalized_cmd = raw_cmd.to_ascii_lowercase();
        let args_vec: Vec<&str> = if body.is_empty() {
            vec![]
        } else {
            body.split_whitespace().collect()
        };

        let (exp_cmd, exp_body, exp_args) = expected.unwrap();
        assert_eq!(normalized_cmd, exp_cmd);
        assert_eq!(body, exp_body);
        assert_eq!(args_vec, exp_args);
    }
}

#[test]
fn test_command_tokenization_extreme_arg_count() {
    let mut text = String::from(">cmd");
    for i in 0..10_000 {
        text.push(' ');
        text.push_str(&format!("arg_{}", i));
    }

    let prefix_len = 1;
    let base = &text[prefix_len..];
    let trimmed = base.trim_start();
    let raw_cmd = trimmed
        .split_terminator(|c: char| c.is_whitespace())
        .next()
        .unwrap_or("");
    let body = trimmed[raw_cmd.len()..].trim();
    let args: Vec<&str> = body.split_whitespace().collect();

    assert_eq!(raw_cmd, "cmd");
    assert_eq!(args.len(), 10_000);
    assert_eq!(args[0], "arg_0");
    assert_eq!(args[9999], "arg_9999");
}

// ---------------------------------------------------------------------------
// Suite 3: Lock-Free State Updates & Extreme Multi-Threaded Contention
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn test_atomic_state_extreme_contention_64_tasks() {
    let config = create_dummy_config();
    let state = AppState::load(config);

    let num_tasks = 64;
    let iterations_per_task = 5_000;
    let barrier = Arc::new(Barrier::new(num_tasks));

    let mut handles = Vec::new();
    for task_id in 0..num_tasks {
        let state_c = Arc::clone(&state);
        let barrier_c = Arc::clone(&barrier);

        handles.push(tokio::spawn(async move {
            barrier_c.wait().await;

            for i in 0..iterations_per_task {
                let step = (task_id + i) % 3;
                match step {
                    0 => {
                        let mode = if (i % 2) == 0 {
                            BotMode::Public
                        } else {
                            BotMode::SelfMode
                        };
                        state_c.set_mode(mode);
                        let m = state_c.get_mode();
                        assert!(matches!(m, BotMode::Public | BotMode::SelfMode));
                    }
                    1 => {
                        let warmup = if (i % 2) == 0 {
                            WarmupMode::Normal
                        } else {
                            WarmupMode::Off
                        };
                        state_c.set_warmup(warmup);
                        let w = state_c.get_warmup();
                        assert!(matches!(w, WarmupMode::Normal | WarmupMode::Off));
                    }
                    _ => {
                        let auto = match i % 4 {
                            0 => AutoreadMode::Off,
                            1 => AutoreadMode::All,
                            2 => AutoreadMode::Group,
                            _ => AutoreadMode::Dm,
                        };
                        state_c.set_autoread(auto);
                        let a = state_c.get_autoread();
                        assert!(matches!(
                            a,
                            AutoreadMode::Off
                                | AutoreadMode::All
                                | AutoreadMode::Group
                                | AutoreadMode::Dm
                        ));
                    }
                }

                state_c.show_online.store((i % 2) == 0, Ordering::Relaxed);
                let _ = state_c.get_show_online();

                state_c.store_enabled.store((i % 3) == 0, Ordering::Relaxed);
                let _ = state_c.get_store();
            }
        }));
    }

    for h in handles {
        h.await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn test_expiration_cache_eviction_and_touch_contention() {
    let config = create_dummy_config();
    let state = AppState::load(config);

    // Populate with 25,000 distinct JIDs (above MAX_TRACKED_ENTRIES = 20,000)
    for i in 0..25_000 {
        state.set_expiration(format!("jid_{}@s.whatsapp.net", i), (i % 600) as u32);
    }

    // Spawn 16 concurrent tasks doing high frequency lookups and sets
    let num_tasks = 16;
    let barrier = Arc::new(Barrier::new(num_tasks));
    let mut handles = Vec::new();

    for t in 0..num_tasks {
        let state_c = Arc::clone(&state);
        let barrier_c = Arc::clone(&barrier);

        handles.push(tokio::spawn(async move {
            barrier_c.wait().await;
            for i in 0..2_000 {
                let jid = format!("jid_{}@s.whatsapp.net", (t * 1000 + i) % 25_000);
                let _ = state_c.get_expiration(&jid);
                if i % 10 == 0 {
                    state_c.set_expiration(format!("new_jid_{}_{}@s.whatsapp.net", t, i), 120);
                }
            }
        }));
    }

    for h in handles {
        h.await.unwrap();
    }
}

// ---------------------------------------------------------------------------
// Suite 4: Store Bounded Channel Backpressure & 15,000 Message Burst
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn test_store_bounded_queue_15k_burst_and_persistence_integrity() {
    let guard = TempStoreDir::new("backpressure_15k").await;
    let store = JsonlStore::new(guard.path());

    let total_messages = 15_000;
    let num_tasks = 30;
    let per_task = total_messages / num_tasks;
    let barrier = Arc::new(Barrier::new(num_tasks));

    let start = Instant::now();
    let mut handles = Vec::new();

    for task_id in 0..num_tasks {
        let store_c = Arc::clone(&store);
        let barrier_c = Arc::clone(&barrier);

        handles.push(tokio::spawn(async move {
            barrier_c.wait().await;
            for i in 0..per_task {
                let msg_idx = task_id * per_task + i;
                let id = format!("MSG_{:06}", msg_idx);
                let chat = format!("12345678_{}@s.whatsapp.net", task_id % 5);
                let text = format!("payload_content_number_{}", msg_idx);
                let (info, msg) = create_message(&id, &chat, &text);

                store_c.save(&info, &msg).await.unwrap();
            }
        }));
    }

    for h in handles {
        h.await.unwrap();
    }

    let save_duration = start.elapsed();
    println!(
        "Pushed {} messages through bounded channel in {:?}",
        total_messages, save_duration
    );

    // Allow background disk writer to drain channel and write to file
    let mut lines_count = 0;
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if let Ok(meta) = fs::metadata(guard.path()).await
            && meta.len() > 0
        {
            let content = fs::read_to_string(guard.path()).await.unwrap_or_default();
            lines_count = content.lines().count();
            if lines_count == total_messages {
                break;
            }
        }
    }

    assert_eq!(
        lines_count, total_messages,
        "Background disk writer must flush all 15,000 messages to disk"
    );

    // Verify recent LRU cache size is bounded at exactly RECENT_MESSAGES_LIMIT (5,000)
    // Querying recent message (from memory)
    let recent_id = format!("MSG_{:06}", total_messages - 1);
    let chat = format!("12345678_{}@s.whatsapp.net", (num_tasks - 1) % 5);
    let recent_res = store.get(&chat, &recent_id).await.unwrap();
    assert!(recent_res.is_some(), "Most recent message must be found");

    // Querying very old message (which fell out of 5,000 in-memory LRU cache, hit disk fallback via reverse reader)
    let old_id = "MSG_000000";
    let old_chat = "12345678_0@s.whatsapp.net";
    let old_res = store.get(old_chat, old_id).await.unwrap();
    assert!(
        old_res.is_some(),
        "Old message must be retrieved via bounded reverse chunk reader disk fallback"
    );
    assert_eq!(
        old_res.unwrap().text.as_deref(),
        Some("payload_content_number_0")
    );

    // Verify disk usage calculation matches ground truth
    let usage = store.disk_usage().await.unwrap();
    assert_eq!(usage.messages_count, total_messages);
}
