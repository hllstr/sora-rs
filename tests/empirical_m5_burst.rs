// tests/empirical_m5_burst.rs
// Empirical Challenger stress tests for Milestone 5 Iteration 3-2.
// Tests high-throughput burst saves (10,000 messages) across 20 concurrent workers
// while performing continuous get and search operations under load.
// Verifies zero corruption, zero deadlocks, exact 5,000 message cache capacity bound,
// and strict chat/tenant isolation under concurrent read/write pressure.
// STRICT: Zero emojis, English only, genuine test implementations.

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

struct BurstStoreGuard {
    dir: PathBuf,
    file: PathBuf,
}

impl BurstStoreGuard {
    async fn new(prefix: &str) -> Self {
        let rand_id = rand::random::<u32>();
        let dir = std::env::temp_dir().join(format!("sora_burst_chal_{}_{}", prefix, rand_id));
        let _ = fs::create_dir_all(&dir).await;
        let file = dir.join("messages.jsonl");
        Self { dir, file }
    }

    fn path(&self) -> &Path {
        &self.file
    }
}

impl Drop for BurstStoreGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn create_burst_msg(id: &str, chat: &str, text: &str) -> (MessageInfo, Message) {
    let info = MessageInfo {
        id: id.to_string(),
        timestamp: chrono::Utc::now(),
        push_name: "BurstWorker".to_string(),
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

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn test_burst_save_10000_concurrency_with_continuous_read_and_search() {
    let guard = BurstStoreGuard::new("burst_10k").await;
    let store = JsonlStore::new(guard.path());

    const NUM_WRITERS: usize = 20;
    const MSGS_PER_WRITER: usize = 500;
    const TOTAL_MSGS: usize = NUM_WRITERS * MSGS_PER_WRITER; // 10,000

    const TENANTS: [&str; 4] = [
        "tenant_alpha@s.whatsapp.net",
        "tenant_beta@s.whatsapp.net",
        "tenant_gamma@s.whatsapp.net",
        "tenant_delta@s.whatsapp.net",
    ];

    let stop_signal = Arc::new(AtomicBool::new(false));
    let read_queries_count = Arc::new(AtomicUsize::new(0));
    let search_queries_count = Arc::new(AtomicUsize::new(0));
    let isolation_violations = Arc::new(AtomicUsize::new(0));
    let corruption_violations = Arc::new(AtomicUsize::new(0));

    // Barrier for 20 writers + 8 continuous readers + 4 continuous searchers = 32 tasks
    const NUM_READERS: usize = 8;
    const NUM_SEARCHERS: usize = 4;
    let barrier = Arc::new(Barrier::new(NUM_WRITERS + NUM_READERS + NUM_SEARCHERS));

    // Launch continuous readers
    let mut reader_handles = Vec::with_capacity(NUM_READERS);
    for reader_idx in 0..NUM_READERS {
        let store = Arc::clone(&store);
        let barrier = Arc::clone(&barrier);
        let stop_signal = Arc::clone(&stop_signal);
        let read_count = Arc::clone(&read_queries_count);
        let iso_viol = Arc::clone(&isolation_violations);
        let corr_viol = Arc::clone(&corruption_violations);

        reader_handles.push(tokio::spawn(async move {
            barrier.wait().await;
            let mut iter = 0usize;
            while !stop_signal.load(Ordering::Relaxed) {
                iter += 1;
                // Query both recently generated IDs and pseudo-random candidates
                let target_w = (reader_idx * 3 + iter) % NUM_WRITERS;
                let target_seq = (iter * 17) % MSGS_PER_WRITER;
                let target_id = format!("BURST_W{:02}_M{:04}", target_w, target_seq);
                let correct_tenant = TENANTS[target_w % 4];
                let wrong_tenant = TENANTS[(target_w + 1) % 4];
                let expected_text = format!(
                    "Payload worker {} seq {} tenant {}",
                    target_w, target_seq, correct_tenant
                );

                // 1. Tenant isolation test: Query with wrong chat must return None!
                match store.get(wrong_tenant, &target_id).await {
                    Ok(Some(_)) => {
                        iso_viol.fetch_add(1, Ordering::SeqCst);
                    }
                    Ok(None) => {}
                    Err(_) => {
                        corr_viol.fetch_add(1, Ordering::SeqCst);
                    }
                }

                // 2. Correct tenant lookup: If found, verify zero corruption of contents
                match store.get(correct_tenant, &target_id).await {
                    Ok(Some(msg)) => {
                        if msg.id != target_id
                            || msg.chat != correct_tenant
                            || msg.text.as_deref() != Some(&expected_text)
                        {
                            corr_viol.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                    Ok(None) => {
                        // Might not be saved yet or flushed yet, which is valid during concurrency
                    }
                    Err(_) => {
                        corr_viol.fetch_add(1, Ordering::SeqCst);
                    }
                }

                // 3. Global lookup (empty chat): If found, verify ID
                match store.get("", &target_id).await {
                    Ok(Some(msg)) => {
                        if msg.id != target_id {
                            corr_viol.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                    Ok(None) => {}
                    Err(_) => {
                        corr_viol.fetch_add(1, Ordering::SeqCst);
                    }
                }

                read_count.fetch_add(3, Ordering::Relaxed);
                tokio::task::yield_now().await;
            }
        }));
    }

    // Launch continuous searchers
    let mut searcher_handles = Vec::with_capacity(NUM_SEARCHERS);
    for searcher_idx in 0..NUM_SEARCHERS {
        let store = Arc::clone(&store);
        let barrier = Arc::clone(&barrier);
        let stop_signal = Arc::clone(&stop_signal);
        let search_count = Arc::clone(&search_queries_count);
        let iso_viol = Arc::clone(&isolation_violations);

        searcher_handles.push(tokio::spawn(async move {
            barrier.wait().await;
            while !stop_signal.load(Ordering::Relaxed) {
                let target_tenant = TENANTS[searcher_idx % 4];
                let other_tenant = TENANTS[(searcher_idx + 1) % 4];

                // Search for target tenant query with other_tenant filter: must NEVER return matches!
                let filter_str = &target_tenant[..12]; // e.g. "tenant_alpha"
                if let Ok(results) = store.search(filter_str, Some(other_tenant), 10).await
                    && !results.is_empty()
                {
                    iso_viol.fetch_add(1, Ordering::SeqCst);
                }

                // Search with correct chat filter: all returned entries must match tenant
                if let Ok(results) = store.search(filter_str, Some(target_tenant), 10).await {
                    for r in results {
                        if r.chat != target_tenant {
                            iso_viol.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                }

                search_count.fetch_add(2, Ordering::Relaxed);
                tokio::task::yield_now().await;
            }
        }));
    }

    // Launch 20 concurrent writer workers
    let mut writer_handles = Vec::with_capacity(NUM_WRITERS);
    for w in 0..NUM_WRITERS {
        let store = Arc::clone(&store);
        let barrier = Arc::clone(&barrier);
        let tenant = TENANTS[w % 4];

        writer_handles.push(tokio::spawn(async move {
            barrier.wait().await;
            for seq in 0..MSGS_PER_WRITER {
                let id = format!("BURST_W{:02}_M{:04}", w, seq);
                let text = format!("Payload worker {} seq {} tenant {}", w, seq, tenant);
                let (info, msg) = create_burst_msg(&id, tenant, &text);
                store.save(&info, &msg).await.expect("save must succeed");
            }
        }));
    }

    // Wait for all 20 writers to complete under strict timeout (zero deadlocks check)
    let writer_result = timeout(Duration::from_secs(45), async {
        for handle in writer_handles {
            handle.await.expect("writer task panicked");
        }
    })
    .await;

    assert!(
        writer_result.is_ok(),
        "Deadlock detected during concurrent 10,000 message burst saves!"
    );

    // Stop continuous readers and searchers
    stop_signal.store(true, Ordering::Relaxed);
    for handle in reader_handles {
        let _ = handle.await;
    }
    for handle in searcher_handles {
        let _ = handle.await;
    }

    let total_reads = read_queries_count.load(Ordering::SeqCst);
    let total_searches = search_queries_count.load(Ordering::SeqCst);
    let total_iso_viols = isolation_violations.load(Ordering::SeqCst);
    let total_corr_viols = corruption_violations.load(Ordering::SeqCst);

    println!(
        "Concurrent stress finished: {} reads, {} searches during 10,000 saves",
        total_reads, total_searches
    );
    assert_eq!(
        total_iso_viols, 0,
        "Tenant isolation was compromised under concurrent load!"
    );
    assert_eq!(
        total_corr_viols, 0,
        "Data corruption detected during concurrent read operations!"
    );

    // Give background writer adequate time to flush batch buffer to disk
    tokio::time::sleep(Duration::from_millis(1500)).await;

    // Verify on-disk file integrity: exactly 10,000 valid JSON lines
    let file = std::fs::File::open(guard.path()).expect("store file must exist on disk");
    let reader = std::io::BufReader::new(file);
    let mut disk_ids = HashSet::new();
    let mut line_count = 0usize;

    for (idx, line_res) in reader.lines().enumerate() {
        let line = line_res.expect("reading disk line failed");
        if line.trim().is_empty() {
            continue;
        }
        line_count += 1;
        let stored: StoredMessage = serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("Line {} corrupted: {}. Raw: {}", idx, e, line));
        disk_ids.insert(stored.id);
    }

    assert_eq!(
        line_count, TOTAL_MSGS,
        "Expected exactly {} lines on disk, but found {}",
        TOTAL_MSGS, line_count
    );
    assert_eq!(
        disk_ids.len(),
        TOTAL_MSGS,
        "Expected {} unique message IDs on disk, but found {}",
        TOTAL_MSGS,
        disk_ids.len()
    );

    // Verify all generated IDs are present on disk
    for w in 0..NUM_WRITERS {
        for seq in 0..MSGS_PER_WRITER {
            let id = format!("BURST_W{:02}_M{:04}", w, seq);
            assert!(
                disk_ids.contains(&id),
                "Missing expected message ID {} on disk",
                id
            );
        }
    }

    // Disk fallback tenant isolation verification on persisted messages
    for sample_w in (0..NUM_WRITERS).step_by(3) {
        for sample_seq in (0..MSGS_PER_WRITER).step_by(50) {
            let id = format!("BURST_W{:02}_M{:04}", sample_w, sample_seq);
            let tenant = TENANTS[sample_w % 4];
            let wrong_tenant = TENANTS[(sample_w + 1) % 4];

            // Matching chat query -> must return Some
            let res = store
                .get(tenant, &id)
                .await
                .expect("get with matching tenant must succeed");
            assert!(
                res.is_some(),
                "Expected message {} to be found with matching tenant {}",
                id,
                tenant
            );

            // Mismatched chat query -> must return None
            let res_wrong = store
                .get(wrong_tenant, &id)
                .await
                .expect("get with wrong tenant must succeed");
            assert!(
                res_wrong.is_none(),
                "Tenant isolation leak: Message {} was returned for wrong tenant {}",
                id,
                wrong_tenant
            );

            // Empty chat query -> must return Some (global lookup)
            let res_global = store
                .get("", &id)
                .await
                .expect("get with empty chat must succeed");
            assert!(res_global.is_some(), "Global lookup for {} failed", id);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn test_cache_capacity_exact_5000_bound_under_10k_burst() {
    // Back store by /dev/null so disk scans return None (len == 0).
    // This isolates in-memory cache capacity and eviction behavior.
    let dev_null = PathBuf::from("/dev/null");
    let store = JsonlStore::new(&dev_null);

    const NUM_WRITERS: usize = 20;
    const MSGS_PER_WRITER: usize = 500;
    const TOTAL_MSGS: usize = NUM_WRITERS * MSGS_PER_WRITER; // 10,000
    const CAPACITY_LIMIT: usize = 5_000;

    let barrier = Arc::new(Barrier::new(NUM_WRITERS));
    let mut writer_handles = Vec::with_capacity(NUM_WRITERS);

    for w in 0..NUM_WRITERS {
        let store = Arc::clone(&store);
        let barrier = Arc::clone(&barrier);

        writer_handles.push(tokio::spawn(async move {
            barrier.wait().await;
            for seq in 0..MSGS_PER_WRITER {
                let id = format!("DEVNULL_W{:02}_M{:04}", w, seq);
                let (info, msg) = create_burst_msg(&id, "bound_test@s.whatsapp.net", "content");
                store.save(&info, &msg).await.expect("save must succeed");
            }
        }));
    }

    let save_res = timeout(Duration::from_secs(30), async {
        for handle in writer_handles {
            handle.await.expect("writer panicked");
        }
    })
    .await;

    assert!(
        save_res.is_ok(),
        "Deadlock occurred during cache bound burst test"
    );

    // Query all 10,000 messages from the store.
    // Count exact number of cached items (returned Some) vs evicted items (returned None).
    let mut cached_count = 0usize;
    let mut evicted_count = 0usize;

    for w in 0..NUM_WRITERS {
        for seq in 0..MSGS_PER_WRITER {
            let id = format!("DEVNULL_W{:02}_M{:04}", w, seq);
            let res = store
                .get("bound_test@s.whatsapp.net", &id)
                .await
                .expect("get must succeed");
            if res.is_some() {
                cached_count += 1;
            } else {
                evicted_count += 1;
            }
        }
    }

    assert_eq!(
        cached_count, CAPACITY_LIMIT,
        "Cache bound violation: Expected exactly {} items in cache, but found {}",
        CAPACITY_LIMIT, cached_count
    );
    assert_eq!(
        evicted_count,
        TOTAL_MSGS - CAPACITY_LIMIT,
        "Expected exactly {} evicted items, but found {}",
        TOTAL_MSGS - CAPACITY_LIMIT,
        evicted_count
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn test_duplicate_id_high_concurrency_cache_invariants() {
    let dev_null = PathBuf::from("/dev/null");
    let store = JsonlStore::new(&dev_null);

    // 1. Fill cache to capacity (5,000 items)
    for i in 0..5_000 {
        let id = format!("DUP_MSG_{:04}", i);
        let (info, msg) = create_burst_msg(&id, "dup_chat@s.whatsapp.net", "Initial text");
        store.save(&info, &msg).await.expect("save must succeed");
    }

    // Verify initial capacity
    for i in 0..5_000 {
        let id = format!("DUP_MSG_{:04}", i);
        assert!(
            store
                .get("dup_chat@s.whatsapp.net", &id)
                .await
                .unwrap()
                .is_some(),
            "Pre-populated item {} not found in cache",
            id
        );
    }

    // 2. Concurrently re-save 1,000 existing IDs with updated text payloads across 10 workers,
    // while concurrently saving 1,000 new IDs across another 10 workers
    const NUM_RE_SAVERS: usize = 10;
    const NUM_NEW_SAVERS: usize = 10;
    let barrier = Arc::new(Barrier::new(NUM_RE_SAVERS + NUM_NEW_SAVERS));

    let mut handles = Vec::new();

    // Re-savers update IDs DUP_MSG_0000..DUP_MSG_0999
    for r in 0..NUM_RE_SAVERS {
        let store = Arc::clone(&store);
        let barrier = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            for i in (r * 100)..((r + 1) * 100) {
                let id = format!("DUP_MSG_{:04}", i);
                let (info, msg) =
                    create_burst_msg(&id, "dup_chat@s.whatsapp.net", "Updated text payload");
                store.save(&info, &msg).await.expect("resave must succeed");
            }
        }));
    }

    // New-savers save IDs NEW_MSG_0000..NEW_MSG_0999
    for n in 0..NUM_NEW_SAVERS {
        let store = Arc::clone(&store);
        let barrier = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            for i in (n * 100)..((n + 1) * 100) {
                let id = format!("NEW_MSG_{:04}", i);
                let (info, msg) =
                    create_burst_msg(&id, "dup_chat@s.whatsapp.net", "New message payload");
                store
                    .save(&info, &msg)
                    .await
                    .expect("new save must succeed");
            }
        }));
    }

    let joined = timeout(Duration::from_secs(30), async {
        for h in handles {
            h.await.expect("resave task panicked");
        }
    })
    .await;

    assert!(
        joined.is_ok(),
        "Deadlock detected during duplicate ID concurrent updates"
    );

    // Check updated IDs: All 1,000 re-saved IDs were promoted to MRU and updated with new text!
    for i in 0..1_000 {
        let id = format!("DUP_MSG_{:04}", i);
        let res = store
            .get("dup_chat@s.whatsapp.net", &id)
            .await
            .expect("get must succeed");
        assert!(
            res.is_some(),
            "Updated ID {} was prematurely evicted from cache!",
            id
        );
        let msg = res.unwrap();
        assert_eq!(
            msg.text.as_deref(),
            Some("Updated text payload"),
            "Payload text for {} was not updated",
            id
        );
    }

    // Check newly saved IDs: All 1,000 new IDs must also be present in cache!
    for i in 0..1_000 {
        let id = format!("NEW_MSG_{:04}", i);
        let res = store
            .get("dup_chat@s.whatsapp.net", &id)
            .await
            .expect("get must succeed");
        assert!(res.is_some(), "New ID {} was not found in cache", id);
    }

    // Count total cached items across all candidate IDs:
    let mut total_cached = 0usize;
    for i in 0..5_000 {
        let id = format!("DUP_MSG_{:04}", i);
        if store
            .get("dup_chat@s.whatsapp.net", &id)
            .await
            .unwrap()
            .is_some()
        {
            total_cached += 1;
        }
    }
    for i in 0..1_000 {
        let id = format!("NEW_MSG_{:04}", i);
        if store
            .get("dup_chat@s.whatsapp.net", &id)
            .await
            .unwrap()
            .is_some()
        {
            total_cached += 1;
        }
    }

    assert_eq!(
        total_cached, 5_000,
        "Cache capacity exceeded or underflowed after duplicate updates! Expected exactly 5,000, found {}",
        total_cached
    );
}
