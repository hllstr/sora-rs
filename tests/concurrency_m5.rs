// tests/concurrency_m5.rs
// Empirical concurrency and I/O stress test suite for Milestone 5.
// Tests rapid save bursts, flush latency, concurrent save and search race conditions,
// bounded reverse searching under load, and pre-warming cache limits.
// STRICT: Zero emojis, English only, genuine test implementations.

use sora_on_rust::store::types::StoredMessage;
use sora_on_rust::store::{JsonlStore, MessageStore, calculate_disk_usage};
use std::collections::HashSet;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::fs;
use tokio::sync::Barrier;
use whatsapp_rust::types::message::MessageInfo;
use whatsapp_rust::waproto::whatsapp::Message;

struct TempStoreGuard {
    dir: PathBuf,
    file: PathBuf,
}

impl TempStoreGuard {
    async fn new(prefix: &str) -> Self {
        let rand_id = rand::random::<u32>();
        let dir = std::env::temp_dir().join(format!("sora_conc_{}_{}", prefix, rand_id));
        let _ = fs::create_dir_all(&dir).await;
        let file = dir.join("messages.jsonl");
        Self { dir, file }
    }

    fn path(&self) -> &Path {
        &self.file
    }
}

impl Drop for TempStoreGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn make_msg(id: &str, text: &str) -> (MessageInfo, Message) {
    let info = MessageInfo {
        id: id.to_string(),
        timestamp: chrono::Utc::now(),
        push_name: "StressTester".to_string(),
        source: whatsapp_rust::wacore::types::message::MessageSource {
            chat: "111222333@s.whatsapp.net".parse().unwrap(),
            sender: "111222333@s.whatsapp.net".parse().unwrap(),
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

#[tokio::test]
async fn test_single_message_flush_latency_and_disk_visibility() {
    let guard = TempStoreGuard::new("flush_latency").await;
    let store = JsonlStore::new(guard.path());

    for i in 0..10 {
        let id = format!("SINGLE_MSG_{:03}", i);
        let text = format!("Isolated message test content payload {}", i);
        let (info, msg) = make_msg(&id, &text);

        store.save(&info, &msg).await.unwrap();

        // Allow background writer brief yield to process and flush
        tokio::time::sleep(Duration::from_millis(30)).await;

        let content = fs::read_to_string(guard.path())
            .await
            .expect("Failed to read store file");
        assert!(
            content.contains(&id),
            "Message {} was not flushed to disk promptly",
            id
        );
        assert!(
            content.contains(&text),
            "Message body {} was not found on disk",
            text
        );
    }
}

#[tokio::test]
async fn test_rapid_save_burst_and_batch_draining() {
    let guard = TempStoreGuard::new("save_burst").await;
    let store = JsonlStore::new(guard.path());

    const BURST_COUNT: usize = 1_000;

    // Send burst of 1,000 messages rapidly
    for i in 0..BURST_COUNT {
        let id = format!("BURST_{:05}", i);
        let text = format!("Rapid burst payload line {:05}", i);
        let (info, msg) = make_msg(&id, &text);
        store.save(&info, &msg).await.unwrap();
    }

    // Wait for writer loop to drain batches and flush
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Open and verify file content directly
    let file = std::fs::File::open(guard.path()).expect("Store file must exist");
    let reader = std::io::BufReader::new(file);

    let mut line_count = 0usize;
    let mut parsed_ids = HashSet::new();

    for line_result in reader.lines() {
        let line = line_result.expect("Line read must succeed without I/O error");
        assert!(!line.is_empty(), "Encountered empty line in JSONL file");

        let stored: StoredMessage = serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("Corrupted JSON line at index {}: {}", line_count, e));

        assert!(
            parsed_ids.insert(stored.id.clone()),
            "Duplicate message ID detected: {}",
            stored.id
        );
        line_count += 1;
    }

    assert_eq!(
        line_count, BURST_COUNT,
        "Total lines written must match burst count exactly"
    );
    assert_eq!(
        parsed_ids.len(),
        BURST_COUNT,
        "All burst IDs must be accounted for"
    );

    // Verify calculate_disk_usage reflects the exact count
    let usage = calculate_disk_usage(guard.path(), &guard.dir);
    assert_eq!(usage.messages_count, BURST_COUNT);
}

#[tokio::test]
async fn test_concurrent_save_and_search_race_conditions() {
    let guard = TempStoreGuard::new("race_stress").await;
    let store = JsonlStore::new(guard.path());

    const NUM_WRITERS: usize = 8;
    const MSGS_PER_WRITER: usize = 100;
    const NUM_READERS: usize = 8;
    const TOTAL_MSGS: usize = NUM_WRITERS * MSGS_PER_WRITER;

    let barrier = Arc::new(Barrier::new(NUM_WRITERS + NUM_READERS));
    let writers_done = Arc::new(AtomicBool::new(false));
    let total_searches_completed = Arc::new(AtomicUsize::new(0));

    let mut writer_handles = Vec::new();
    for writer_id in 0..NUM_WRITERS {
        let store_c = store.clone();
        let barrier_c = barrier.clone();
        let handle = tokio::spawn(async move {
            barrier_c.wait().await;
            for i in 0..MSGS_PER_WRITER {
                let id = format!("W{:02}_M{:04}", writer_id, i);
                let text = format!("Concurrent text marker writer_{} seq_{}", writer_id, i);
                let (info, msg) = make_msg(&id, &text);
                store_c.save(&info, &msg).await.unwrap();

                if i % 10 == 0 {
                    tokio::task::yield_now().await;
                }
            }
        });
        writer_handles.push(handle);
    }

    let mut reader_handles = Vec::new();
    for reader_id in 0..NUM_READERS {
        let store_c = store.clone();
        let barrier_c = barrier.clone();
        let writers_done_c = writers_done.clone();
        let searches_c = total_searches_completed.clone();

        let handle = tokio::spawn(async move {
            barrier_c.wait().await;
            let target_kw = format!("writer_{}", reader_id % NUM_WRITERS);
            let mut iter_count = 0usize;

            while !writers_done_c.load(Ordering::Acquire) || iter_count < 20 {
                iter_count += 1;

                // Search with limit
                let search_res = store_c.search(&target_kw, None, 5).await;
                assert!(
                    search_res.is_ok(),
                    "store.search failed during concurrent writes: {:?}",
                    search_res.err()
                );
                let matches = search_res.unwrap();
                for m in &matches {
                    assert!(
                        !m.id.is_empty(),
                        "Returned message has empty ID: corrupted line"
                    );
                }

                // Query specific ID
                let target_id = format!("W{:02}_M{:04}", reader_id % NUM_WRITERS, iter_count % 50);
                let get_res = store_c.get("111222333@s.whatsapp.net", &target_id).await;
                assert!(
                    get_res.is_ok(),
                    "store.get failed during concurrent writes: {:?}",
                    get_res.err()
                );

                searches_c.fetch_add(1, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
        reader_handles.push(handle);
    }

    // Wait for all writers to complete
    for h in writer_handles {
        h.await.expect("Writer task panicked");
    }
    writers_done.store(true, Ordering::Release);

    // Wait for all readers to finish
    for h in reader_handles {
        h.await.expect("Reader task panicked");
    }

    let searches = total_searches_completed.load(Ordering::Relaxed);
    assert!(
        searches > 50,
        "Readers should have completed substantial queries (completed: {})",
        searches
    );

    // Give writer queue final drain window
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Verify all 800 messages are intact on disk
    let file = std::fs::File::open(guard.path()).unwrap();
    let reader = std::io::BufReader::new(file);
    let mut verified_ids = HashSet::new();

    for line_res in reader.lines() {
        let line = line_res.unwrap();
        let stored: StoredMessage = serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("Corrupted line during concurrent test: {}", e));
        verified_ids.insert(stored.id);
    }

    assert_eq!(
        verified_ids.len(),
        TOTAL_MSGS,
        "All {} messages must be verified on disk without loss or corruption",
        TOTAL_MSGS
    );
}

#[tokio::test]
async fn test_large_line_boundary_under_concurrency() {
    let guard = TempStoreGuard::new("large_lines").await;
    let store = JsonlStore::new(guard.path());

    // Messages exceeding 64KB chunk size
    const NUM_LARGE: usize = 20;
    const PAYLOAD_LEN: usize = 70_000;

    let payload_body = "A".repeat(PAYLOAD_LEN);

    for i in 0..NUM_LARGE {
        let id = format!("LARGE_{:03}", i);
        let text = format!("MARKER_LARGE_{:03} {}", i, payload_body);
        let (info, msg) = make_msg(&id, &text);
        store.save(&info, &msg).await.unwrap();
    }

    tokio::time::sleep(Duration::from_millis(250)).await;

    // Search for individual large messages
    for i in (0..NUM_LARGE).step_by(3) {
        let kw = format!("MARKER_LARGE_{:03}", i);
        let results = store.search(&kw, None, 1).await.unwrap();
        assert_eq!(results.len(), 1, "Failed to find large message {}", i);
        assert_eq!(results[0].id, format!("LARGE_{:03}", i));

        let text_content = results[0].text.as_ref().unwrap();
        assert!(
            text_content.len() >= PAYLOAD_LEN,
            "Reconstructed payload was truncated: len={}",
            text_content.len()
        );
    }
}

#[tokio::test]
async fn test_prewarm_cache_boundary_above_recent_limit() {
    let guard = TempStoreGuard::new("prewarm").await;

    // Pre-populate a file with 5,500 messages
    const TOTAL_PREWARM: usize = 5_500;
    {
        use std::io::Write;
        let mut file = std::fs::File::create(guard.path()).unwrap();
        for i in 0..TOTAL_PREWARM {
            let id = format!("PRE_{:05}", i);
            let text = format!("Prewarmed content message {:05}", i);
            let (info, msg) = make_msg(&id, &text);
            let stored = StoredMessage::from_inbound(&info, &msg);
            let line = serde_json::to_string(&stored).unwrap();
            writeln!(file, "{}", line).unwrap();
        }
    }

    // Initialize JsonlStore; it will pre-warm cache from file
    let store = JsonlStore::new(guard.path());

    // The most recent 5,000 messages (indices 500..5500) should be in cache
    let recent_hit = store
        .get("111222333@s.whatsapp.net", "PRE_05499")
        .await
        .unwrap();
    assert!(recent_hit.is_some(), "Latest message must be in cache");
    assert_eq!(recent_hit.unwrap().id, "PRE_05499");

    // Message 100 is outside the top 5,000 (oldest), so cache miss occurs.
    // It must fall back to disk reverse read and succeed.
    let disk_fallback = store
        .get("111222333@s.whatsapp.net", "PRE_00100")
        .await
        .unwrap();
    assert!(
        disk_fallback.is_some(),
        "Old message outside top 5,000 must be found via disk fallback"
    );
    assert_eq!(disk_fallback.unwrap().id, "PRE_00100");
}
