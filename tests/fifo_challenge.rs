// tests/fifo_challenge.rs
// Empirical Challenger stress tests for Milestone 5 Iteration 2-2.
// Evaluates concurrent FIFO cache eviction, cache size bounds, duplicate ID handling,
// lock-order deadlocks, and cache-disk consistency under high-throughput load.
// STRICT: Zero emojis, English only.

use sora_on_rust::store::types::StoredMessage;
use sora_on_rust::store::{JsonlStore, MessageStore};
use std::collections::HashSet;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::fs;
use tokio::sync::Barrier;
use tokio::time::timeout;
use whatsapp_rust::types::message::MessageInfo;
use whatsapp_rust::waproto::whatsapp::Message;

struct ChallengeStoreGuard {
    dir: PathBuf,
    file: PathBuf,
}

impl ChallengeStoreGuard {
    async fn new(prefix: &str) -> Self {
        let rand_id = rand::random::<u32>();
        let dir = std::env::temp_dir().join(format!("sora_fifo_chal_{}_{}", prefix, rand_id));
        let _ = fs::create_dir_all(&dir).await;
        let file = dir.join("messages.jsonl");
        Self { dir, file }
    }

    fn path(&self) -> &Path {
        &self.file
    }
}

impl Drop for ChallengeStoreGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn create_test_message(id: &str, chat: &str, text: &str) -> (MessageInfo, Message) {
    let info = MessageInfo {
        id: id.to_string(),
        timestamp: chrono::Utc::now(),
        push_name: "ChallengerBot".to_string(),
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

#[tokio::test]
async fn test_sequential_fifo_eviction_exact_boundary() {
    // RECENT_MESSAGES_LIMIT is 5,000.
    // Ingest 7,000 messages sequentially into a store backed by /dev/null
    // so disk fallbacks return None (metadata len == 0).
    // This isolates in-memory cache retention.
    let dev_null = PathBuf::from("/dev/null");
    let store = JsonlStore::new(&dev_null);

    const TOTAL_MSGS: usize = 7_000;
    const LIMIT: usize = 5_000;

    for i in 0..TOTAL_MSGS {
        let id = format!("SEQ_MSG_{:05}", i);
        let (info, msg) = create_test_message(&id, "12345@s.whatsapp.net", "content");
        store.save(&info, &msg).await.expect("save must succeed");
    }

    // Verify oldest 2,000 messages (0..2000) have been evicted from cache
    for i in 0..(TOTAL_MSGS - LIMIT) {
        let id = format!("SEQ_MSG_{:05}", i);
        let res = store
            .get("12345@s.whatsapp.net", &id)
            .await
            .expect("get must succeed");
        assert!(
            res.is_none(),
            "Message {} should have been evicted from cache, but was found",
            id
        );
    }

    // Verify newest 5,000 messages (2000..7000) remain in cache
    let mut cached_count = 0usize;
    for i in (TOTAL_MSGS - LIMIT)..TOTAL_MSGS {
        let id = format!("SEQ_MSG_{:05}", i);
        let res = store
            .get("12345@s.whatsapp.net", &id)
            .await
            .expect("get must succeed");
        assert!(
            res.is_some(),
            "Message {} should remain in cache, but was not found",
            id
        );
        cached_count += 1;
    }

    assert_eq!(
        cached_count, LIMIT,
        "Exactly LIMIT messages must remain in cache"
    );
}

#[tokio::test]
async fn test_high_throughput_concurrent_save_and_eviction_no_deadlock() {
    let guard = ChallengeStoreGuard::new("concurrent_load").await;
    let store = JsonlStore::new(guard.path());

    const NUM_WORKERS: usize = 20;
    const MSGS_PER_WORKER: usize = 500;
    const TOTAL_MSGS: usize = NUM_WORKERS * MSGS_PER_WORKER; // 10,000 messages

    let barrier = Arc::new(Barrier::new(NUM_WORKERS));
    let mut handles = Vec::with_capacity(NUM_WORKERS);

    let start_time = std::time::Instant::now();

    for worker_id in 0..NUM_WORKERS {
        let store_clone = store.clone();
        let barrier_clone = barrier.clone();

        let handle = tokio::spawn(async move {
            barrier_clone.wait().await;
            for i in 0..MSGS_PER_WORKER {
                let id = format!("W{:02}_M{:04}", worker_id, i);
                let text = format!("Payload from worker {} sequence {}", worker_id, i);
                let (info, msg) = create_test_message(&id, "999888@s.whatsapp.net", &text);
                store_clone
                    .save(&info, &msg)
                    .await
                    .expect("save must succeed under concurrent load");
            }
        });
        handles.push(handle);
    }

    // Wrap worker joins in a 30-second timeout to catch deadlocks
    let join_all = async {
        for h in handles {
            h.await.expect("worker task panicked");
        }
    };

    let result = timeout(Duration::from_secs(30), join_all).await;
    assert!(
        result.is_ok(),
        "High-throughput concurrent save deadlocked or timed out after 30s"
    );

    let elapsed = start_time.elapsed();
    println!(
        "Ingested {} messages concurrently across {} workers in {:?}",
        TOTAL_MSGS, NUM_WORKERS, elapsed
    );

    // Give writer task a moment to drain the 10,000 lines to disk
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Verify all 10,000 messages reached disk intact
    let file = std::fs::File::open(guard.path()).expect("store file must exist");
    let reader = std::io::BufReader::new(file);
    let mut verified_ids = HashSet::with_capacity(TOTAL_MSGS);

    for line_result in reader.lines() {
        let line = line_result.expect("line read must succeed");
        let stored: StoredMessage = serde_json::from_str(&line).expect("JSON must be valid");
        verified_ids.insert(stored.id);
    }

    assert_eq!(
        verified_ids.len(),
        TOTAL_MSGS,
        "All 10,000 messages must be present on disk without corruption or omission"
    );
}

#[tokio::test]
async fn test_concurrent_save_cache_size_boundary_on_dev_null() {
    // Tests that after concurrent ingestion into an isolated in-memory store (/dev/null),
    // the final cache size does not exceed RECENT_MESSAGES_LIMIT (5,000).
    let dev_null = PathBuf::from("/dev/null");
    let store = JsonlStore::new(&dev_null);

    const NUM_WORKERS: usize = 20;
    const MSGS_PER_WORKER: usize = 500;
    const LIMIT: usize = 5_000;

    let barrier = Arc::new(Barrier::new(NUM_WORKERS));
    let mut handles = Vec::with_capacity(NUM_WORKERS);

    for worker_id in 0..NUM_WORKERS {
        let store_clone = store.clone();
        let barrier_clone = barrier.clone();

        let handle = tokio::spawn(async move {
            barrier_clone.wait().await;
            for i in 0..MSGS_PER_WORKER {
                let id = format!("CW{:02}_M{:04}", worker_id, i);
                let (info, msg) = create_test_message(&id, "bench@s.whatsapp.net", "data");
                store_clone
                    .save(&info, &msg)
                    .await
                    .expect("save must succeed");
            }
        });
        handles.push(handle);
    }

    for h in handles {
        h.await.expect("task panicked");
    }

    // Now query all 10,000 IDs.
    // Because disk fallback returns None for /dev/null, only items currently in
    // `recent` will return Some.
    let mut cached_count = 0usize;
    for worker_id in 0..NUM_WORKERS {
        for i in 0..MSGS_PER_WORKER {
            let id = format!("CW{:02}_M{:04}", worker_id, i);
            if store
                .get("bench@s.whatsapp.net", &id)
                .await
                .unwrap()
                .is_some()
            {
                cached_count += 1;
            }
        }
    }

    assert_eq!(
        cached_count, LIMIT,
        "Cache size after concurrent burst must be exactly {}, but found {}",
        LIMIT, cached_count
    );
}

#[tokio::test]
async fn test_concurrent_read_write_heavy_contention() {
    let guard = ChallengeStoreGuard::new("read_write_contention").await;
    let store = JsonlStore::new(guard.path());

    const NUM_WRITERS: usize = 8;
    const NUM_READERS: usize = 12;
    const WRITES_PER_WORKER: usize = 200;

    let barrier = Arc::new(Barrier::new(NUM_WRITERS + NUM_READERS));
    let stop_readers = Arc::new(AtomicBool::new(false));
    let read_count = Arc::new(AtomicUsize::new(0));

    let mut writer_handles = Vec::new();
    for w in 0..NUM_WRITERS {
        let store_clone = store.clone();
        let barrier_clone = barrier.clone();
        writer_handles.push(tokio::spawn(async move {
            barrier_clone.wait().await;
            for i in 0..WRITES_PER_WORKER {
                let id = format!("RW_W{:02}_M{:04}", w, i);
                let text = format!("RW content text seq {}", i);
                let (info, msg) = create_test_message(&id, "rw@s.whatsapp.net", &text);
                store_clone.save(&info, &msg).await.unwrap();
                if i % 20 == 0 {
                    tokio::task::yield_now().await;
                }
            }
        }));
    }

    let mut reader_handles = Vec::new();
    for _r in 0..NUM_READERS {
        let store_clone = store.clone();
        let barrier_clone = barrier.clone();
        let stop_clone = stop_readers.clone();
        let read_count_clone = read_count.clone();

        reader_handles.push(tokio::spawn(async move {
            barrier_clone.wait().await;
            let mut round = 0usize;
            while !stop_clone.load(Ordering::Relaxed) {
                round += 1;
                let target_w = round % NUM_WRITERS;
                let target_m = round % WRITES_PER_WORKER;
                let target_id = format!("RW_W{:02}_M{:04}", target_w, target_m);

                let res = store_clone.get("rw@s.whatsapp.net", &target_id).await;
                assert!(res.is_ok(), "get should never error during concurrent load");

                let search_res = store_clone.search("RW content", None, 5).await;
                assert!(
                    search_res.is_ok(),
                    "search should never error during concurrent load"
                );

                read_count_clone.fetch_add(1, Ordering::Relaxed);
                tokio::task::yield_now().await;
            }
        }));
    }

    // Await all writers
    for h in writer_handles {
        h.await.unwrap();
    }
    stop_readers.store(true, Ordering::Relaxed);

    // Await all readers
    for h in reader_handles {
        h.await.unwrap();
    }

    let total_reads = read_count.load(Ordering::Relaxed);
    assert!(
        total_reads > 100,
        "Readers must execute substantially under concurrent load, completed {}",
        total_reads
    );
}

#[tokio::test]
async fn test_duplicate_message_id_premature_eviction_vulnerability() {
    // Empirical reproduction:
    // If an existing cached message ID is re-saved (e.g. edit or network retry),
    // recent_order receives duplicate entries without deduplication.
    // When cache reaches capacity, popping the old duplicate ID from the front
    // immediately removes the entry from `recent`, even though the message was re-saved
    // as the most recent entry and sits at the back of `recent_order`.
    let dev_null = PathBuf::from("/dev/null");
    let store = JsonlStore::new(&dev_null);

    // 1. Save MSG_DUP_001
    let (info_orig, msg_orig) =
        create_test_message("MSG_DUP_001", "chat@s.whatsapp.net", "original");
    store.save(&info_orig, &msg_orig).await.unwrap();

    // 2. Save 4,999 distinct filler messages
    for i in 0..4_999 {
        let id = format!("FILLER_{:04}", i);
        let (info, msg) = create_test_message(&id, "chat@s.whatsapp.net", "filler");
        store.save(&info, &msg).await.unwrap();
    }

    // Cache now contains exactly 5,000 messages (MSG_DUP_001 + 4,999 fillers).
    // MSG_DUP_001 is at the front of recent_order.
    assert!(
        store
            .get("chat@s.whatsapp.net", "MSG_DUP_001")
            .await
            .unwrap()
            .is_some()
    );

    // 3. Save MSG_DUP_001 AGAIN (e.g. an edit or retry with updated content)
    let (info_updated, msg_updated) =
        create_test_message("MSG_DUP_001", "chat@s.whatsapp.net", "updated");
    store.save(&info_updated, &msg_updated).await.unwrap();

    // 4. Save ONE additional new message: "FILLER_NEW"
    let (info_new, msg_new) =
        create_test_message("FILLER_NEW", "chat@s.whatsapp.net", "new filler");
    store.save(&info_new, &msg_new).await.unwrap();

    // Empirically observe: MSG_DUP_001 has been prematurely evicted from cache
    // even though it was re-saved immediately before FILLER_NEW!
    let dup_check = store
        .get("chat@s.whatsapp.net", "MSG_DUP_001")
        .await
        .unwrap();

    println!(
        "Observation: Duplicate ID MSG_DUP_001 presence in cache after eviction trigger = {}",
        dup_check.is_some()
    );
    assert!(
        dup_check.is_some(),
        "Re-saved duplicate ID must be retained in cache"
    );
    assert_eq!(
        dup_check.unwrap().text.as_deref(),
        Some("updated"),
        "Retained message must have updated content"
    );
}

#[tokio::test]
async fn test_disk_fallback_chat_filter_leak_vulnerability() {
    // Empirical reproduction:
    // In src/store/mod.rs (lines 294-301), when searching disk fallback,
    // if target_chat != msg.chat, `fallback = Some(msg)` is stored and returned at line 317.
    // Consequently, when a message is on disk, querying with a mismatched chat JID returns
    // the record instead of None, leaking messages across chats.
    let guard = ChallengeStoreGuard::new("chat_leak").await;
    let store = JsonlStore::new(guard.path());

    let (info, msg) = create_test_message(
        "MSG_SECRET_01",
        "chat_private@s.whatsapp.net",
        "confidential",
    );
    store.save(&info, &msg).await.unwrap();

    // In-memory verification: in-memory path returns None on chat mismatch
    let cache_query = store
        .get("chat_other@s.whatsapp.net", "MSG_SECRET_01")
        .await
        .unwrap();
    assert!(
        cache_query.is_none(),
        "In-memory cache must return None on chat mismatch"
    );

    // Wait for message to reach disk
    tokio::time::sleep(Duration::from_millis(150)).await;

    // Evict MSG_SECRET_01 from in-memory cache by adding 5,000 filler messages
    for i in 0..5_000 {
        let id = format!("EVICT_{:04}", i);
        let (info, msg) = create_test_message(&id, "chat_filler@s.whatsapp.net", "filler");
        store.save(&info, &msg).await.unwrap();
    }

    // Now MSG_SECRET_01 is evicted from in-memory cache.
    // Querying with mismatched chat now hits the disk fallback path.
    let disk_query = store
        .get("chat_other@s.whatsapp.net", "MSG_SECRET_01")
        .await
        .unwrap();

    println!(
        "Observation: Disk fallback query with mismatched chat returned: {:?}",
        disk_query
    );

    assert!(
        disk_query.is_none(),
        "Disk fallback must return None on chat mismatch to enforce tenant isolation"
    );
}
