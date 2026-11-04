// tests/empirical_m5_iter2.rs
// Independent empirical challenger harness for Milestone 5 Iteration 2.
// Evaluates:
// 1. Strict FIFO eviction ordering after startup pre-warming.
// 2. Chat filter boundary isolation in in-memory and disk fallback paths.
// 3. Multi-message sequential and massive eviction rollover.
// 4. Concurrent race conditions on chat isolation.
// STRICT: Zero emojis, English only, genuine test implementations.

use sora_on_rust::store::{JsonlStore, MessageStore};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::fs;
use whatsapp_rust::types::message::MessageInfo;
use whatsapp_rust::waproto::whatsapp::Message;

const RECENT_MESSAGES_LIMIT: usize = 5_000;

struct AutoCleanupDir {
    dir: PathBuf,
    file: PathBuf,
}

impl AutoCleanupDir {
    async fn new(prefix: &str) -> Self {
        let rand_id = rand::random::<u32>();
        let dir = std::env::temp_dir().join(format!("sora_chal_{}_{}", prefix, rand_id));
        let _ = fs::create_dir_all(&dir).await;
        let file = dir.join("messages.jsonl");
        Self { dir, file }
    }

    fn path(&self) -> &Path {
        &self.file
    }
}

impl Drop for AutoCleanupDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn build_test_message(id: &str, chat: &str, text: &str) -> (MessageInfo, Message) {
    let info = MessageInfo {
        id: id.to_string(),
        timestamp: chrono::Utc::now(),
        push_name: "ChallengerUser".to_string(),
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
async fn challenge_prewarm_multi_step_fifo_eviction() {
    let guard = AutoCleanupDir::new("fifo_multistep").await;

    // 1. Populate JSONL file with 5,000 messages (PRE_00000 to PRE_04999)
    let mut file_data = Vec::with_capacity(RECENT_MESSAGES_LIMIT * 128);
    for i in 0..RECENT_MESSAGES_LIMIT {
        let line = format!(
            r#"{{"id":"PRE_{:05}","chat":"chat_primary@s.whatsapp.net","sender":"sender@s.whatsapp.net","push_name":"PrewarmUser","timestamp":{},"message_type":"text","text":"prewarm_text_{}"}}"#,
            i,
            2000 + i,
            i
        );
        file_data.extend_from_slice(line.as_bytes());
        file_data.push(b'\n');
    }
    fs::write(guard.path(), &file_data).await.unwrap();

    // 2. Initialize JsonlStore to pre-warm from file
    let store = JsonlStore::new(guard.path());

    // Allow background task to initialize
    tokio::time::sleep(Duration::from_millis(20)).await;

    // Remove the backing file so that disk fallback returns None.
    // Consequently, store.get() returns Some ONLY if the entry is in the in-memory cache.
    let _ = fs::remove_file(guard.path()).await;

    // Verify initial pre-warmed state: both oldest and newest are in cache
    let oldest_init = store
        .get("chat_primary@s.whatsapp.net", "PRE_00000")
        .await
        .unwrap();
    assert!(
        oldest_init.is_some(),
        "Oldest pre-warmed message must be in cache"
    );

    let newest_init = store
        .get("chat_primary@s.whatsapp.net", "PRE_04999")
        .await
        .unwrap();
    assert!(
        newest_init.is_some(),
        "Newest pre-warmed message must be in cache"
    );

    // 3. Sequentially save 100 new messages, verifying strict step-by-step FIFO eviction
    const STEP_COUNT: usize = 100;
    for step in 0..STEP_COUNT {
        let new_id = format!("NEW_STEP_{:05}", step);
        let (info, msg) = build_test_message(
            &new_id,
            "chat_primary@s.whatsapp.net",
            &format!("new_step_payload_{}", step),
        );
        store.save(&info, &msg).await.unwrap();

        // Eviction assertion: PRE_{step} MUST be evicted from cache
        let evicted_id = format!("PRE_{:05}", step);
        let evicted_res = store
            .get("chat_primary@s.whatsapp.net", &evicted_id)
            .await
            .unwrap();
        assert!(
            evicted_res.is_none(),
            "Step {}: Expected {} to be evicted from in-memory cache, but it was found",
            step,
            evicted_id
        );

        // Retention assertion: PRE_{step + 1} MUST still be in cache
        let next_oldest_id = format!("PRE_{:05}", step + 1);
        let next_res = store
            .get("chat_primary@s.whatsapp.net", &next_oldest_id)
            .await
            .unwrap();
        assert!(
            next_res.is_some(),
            "Step {}: Expected {} to still be present in in-memory cache",
            step,
            next_oldest_id
        );

        // Retention assertion: The newest pre-warmed message (PRE_04999) MUST remain in cache
        let newest_res = store
            .get("chat_primary@s.whatsapp.net", "PRE_04999")
            .await
            .unwrap();
        assert!(
            newest_res.is_some(),
            "Step {}: Newest pre-warmed message PRE_04999 must never be prematurely evicted",
            step
        );

        // Newly added message must be present in cache
        let new_res = store
            .get("chat_primary@s.whatsapp.net", &new_id)
            .await
            .unwrap();
        assert!(
            new_res.is_some(),
            "Step {}: Newly saved message {} must be present in in-memory cache",
            step,
            new_id
        );
    }
}

#[tokio::test]
async fn challenge_prewarm_massive_rollover_eviction() {
    let guard = AutoCleanupDir::new("fifo_rollover").await;

    // 1. Populate 5,000 pre-warmed messages
    let mut file_data = Vec::with_capacity(RECENT_MESSAGES_LIMIT * 128);
    for i in 0..RECENT_MESSAGES_LIMIT {
        let line = format!(
            r#"{{"id":"PRE_{:05}","chat":"chat_rollover@s.whatsapp.net","sender":"sender@s.whatsapp.net","push_name":"RolloverUser","timestamp":{},"message_type":"text","text":"prewarm_{}"}}"#,
            i,
            3000 + i,
            i
        );
        file_data.extend_from_slice(line.as_bytes());
        file_data.push(b'\n');
    }
    fs::write(guard.path(), &file_data).await.unwrap();

    let store = JsonlStore::new(guard.path());
    tokio::time::sleep(Duration::from_millis(20)).await;
    let _ = fs::remove_file(guard.path()).await;

    // 2. Overwrite entire cache with 5,000 new messages
    for i in 0..RECENT_MESSAGES_LIMIT {
        let id = format!("ROLLOVER_{:05}", i);
        let (info, msg) = build_test_message(
            &id,
            "chat_rollover@s.whatsapp.net",
            &format!("rollover_text_{}", i),
        );
        store.save(&info, &msg).await.unwrap();
    }

    // 3. Verify that zero PRE_* messages remain in cache (spot check 100 samples)
    for i in (0..RECENT_MESSAGES_LIMIT).step_by(50) {
        let pre_id = format!("PRE_{:05}", i);
        let res = store
            .get("chat_rollover@s.whatsapp.net", &pre_id)
            .await
            .unwrap();
        assert!(
            res.is_none(),
            "Pre-warmed message {} should have been evicted by massive rollover",
            pre_id
        );
    }

    // 4. Verify all ROLLOVER_* messages are in cache
    let first_new = store
        .get("chat_rollover@s.whatsapp.net", "ROLLOVER_00000")
        .await
        .unwrap();
    assert!(
        first_new.is_some(),
        "ROLLOVER_00000 must be present in cache"
    );

    let last_new = store
        .get("chat_rollover@s.whatsapp.net", "ROLLOVER_04999")
        .await
        .unwrap();
    assert!(
        last_new.is_some(),
        "ROLLOVER_04999 must be present in cache"
    );
}

#[tokio::test]
async fn challenge_prewarm_partial_capacity_growth_and_eviction() {
    let guard = AutoCleanupDir::new("fifo_partial").await;

    // 1. Populate only 50 messages in the file
    const INITIAL_COUNT: usize = 50;
    let mut file_data = Vec::with_capacity(INITIAL_COUNT * 128);
    for i in 0..INITIAL_COUNT {
        let line = format!(
            r#"{{"id":"PARTIAL_{:03}","chat":"chat_part@s.whatsapp.net","sender":"sender@s.whatsapp.net","push_name":"PartialUser","timestamp":{},"message_type":"text","text":"partial_{}"}}"#,
            i,
            4000 + i,
            i
        );
        file_data.extend_from_slice(line.as_bytes());
        file_data.push(b'\n');
    }
    fs::write(guard.path(), &file_data).await.unwrap();

    let store = JsonlStore::new(guard.path());
    tokio::time::sleep(Duration::from_millis(20)).await;
    let _ = fs::remove_file(guard.path()).await;

    // 2. Add 4,950 messages to reach exactly 5,000 capacity
    const FILL_COUNT: usize = RECENT_MESSAGES_LIMIT - INITIAL_COUNT;
    for i in 0..FILL_COUNT {
        let id = format!("FILL_{:04}", i);
        let (info, msg) =
            build_test_message(&id, "chat_part@s.whatsapp.net", &format!("fill_text_{}", i));
        store.save(&info, &msg).await.unwrap();
    }

    // At exactly 5,000 entries, no eviction should have taken place yet
    let first_entry = store
        .get("chat_part@s.whatsapp.net", "PARTIAL_000")
        .await
        .unwrap();
    assert!(
        first_entry.is_some(),
        "PARTIAL_000 must still be present at capacity limit"
    );

    let last_partial = store
        .get("chat_part@s.whatsapp.net", "PARTIAL_049")
        .await
        .unwrap();
    assert!(
        last_partial.is_some(),
        "PARTIAL_049 must still be present at capacity limit"
    );

    // 3. Save 1 additional message, exceeding the 5,000 limit
    let (info, msg) = build_test_message(
        "OVERFLOW_001",
        "chat_part@s.whatsapp.net",
        "overflow_content",
    );
    store.save(&info, &msg).await.unwrap();

    // Now PARTIAL_000 must be evicted
    let evicted_first = store
        .get("chat_part@s.whatsapp.net", "PARTIAL_000")
        .await
        .unwrap();
    assert!(
        evicted_first.is_none(),
        "PARTIAL_000 must be evicted when exceeding limit"
    );

    let next_oldest = store
        .get("chat_part@s.whatsapp.net", "PARTIAL_001")
        .await
        .unwrap();
    assert!(
        next_oldest.is_some(),
        "PARTIAL_001 must become the new oldest cached entry"
    );

    let overflow = store
        .get("chat_part@s.whatsapp.net", "OVERFLOW_001")
        .await
        .unwrap();
    assert!(
        overflow.is_some(),
        "OVERFLOW_001 must be present in in-memory cache"
    );
}

#[tokio::test]
async fn challenge_chat_filter_isolation_in_memory_and_fallback() {
    let guard = AutoCleanupDir::new("chat_isolation").await;

    // Create a pre-warmed file with an old message (will be on disk only)
    let old_line = r#"{"id":"DISK_ONLY_001","chat":"disk_chat@s.whatsapp.net","sender":"disk_sender@s.whatsapp.net","push_name":"DiskUser","timestamp":1000,"message_type":"text","text":"disk_content"}"#;
    fs::write(guard.path(), format!("{}\n", old_line))
        .await
        .unwrap();

    let store = JsonlStore::new(guard.path());

    // Save in-memory messages to 3 distinct chats
    let (info_a, msg_a) = build_test_message(
        "MEM_ALPHA_001",
        "alpha_chat@s.whatsapp.net",
        "Alpha secret text",
    );
    let (info_b, msg_b) = build_test_message(
        "MEM_BETA_001",
        "beta_chat@s.whatsapp.net",
        "Beta secret text",
    );
    let (info_g, msg_g) =
        build_test_message("MEM_GROUP_001", "123456789@g.us", "Group discussion text");

    store.save(&info_a, &msg_a).await.unwrap();
    store.save(&info_b, &msg_b).await.unwrap();
    store.save(&info_g, &msg_g).await.unwrap();

    // Verification 1: In-memory exact chat matches
    let hit_a = store
        .get("alpha_chat@s.whatsapp.net", "MEM_ALPHA_001")
        .await
        .unwrap();
    assert!(hit_a.is_some());
    assert_eq!(hit_a.unwrap().text.as_deref(), Some("Alpha secret text"));

    let hit_b = store
        .get("beta_chat@s.whatsapp.net", "MEM_BETA_001")
        .await
        .unwrap();
    assert!(hit_b.is_some());
    assert_eq!(hit_b.unwrap().text.as_deref(), Some("Beta secret text"));

    let hit_g = store.get("123456789@g.us", "MEM_GROUP_001").await.unwrap();
    assert!(hit_g.is_some());
    assert_eq!(
        hit_g.unwrap().text.as_deref(),
        Some("Group discussion text")
    );

    // Verification 2: In-memory chat filter isolation (MUST return None on mismatch)
    let leak_a_in_b = store
        .get("beta_chat@s.whatsapp.net", "MEM_ALPHA_001")
        .await
        .unwrap();
    assert!(
        leak_a_in_b.is_none(),
        "CRITICAL: Cached message Alpha leaked to Beta chat query!"
    );

    let leak_a_in_g = store.get("123456789@g.us", "MEM_ALPHA_001").await.unwrap();
    assert!(
        leak_a_in_g.is_none(),
        "CRITICAL: Cached message Alpha leaked to Group chat query!"
    );

    let leak_b_in_a = store
        .get("alpha_chat@s.whatsapp.net", "MEM_BETA_001")
        .await
        .unwrap();
    assert!(
        leak_b_in_a.is_none(),
        "CRITICAL: Cached message Beta leaked to Alpha chat query!"
    );

    let leak_g_in_b = store
        .get("beta_chat@s.whatsapp.net", "MEM_GROUP_001")
        .await
        .unwrap();
    assert!(
        leak_g_in_b.is_none(),
        "CRITICAL: Cached group message leaked to Beta chat query!"
    );

    // Verification 3: In-memory empty chat filter (global ID lookup must succeed)
    let global_a = store.get("", "MEM_ALPHA_001").await.unwrap();
    assert!(
        global_a.is_some(),
        "Global query with empty chat filter should find cached message A"
    );
    assert_eq!(global_a.unwrap().id, "MEM_ALPHA_001");

    let global_b = store.get("", "MEM_BETA_001").await.unwrap();
    assert!(
        global_b.is_some(),
        "Global query with empty chat filter should find cached message B"
    );
    assert_eq!(global_b.unwrap().id, "MEM_BETA_001");

    // Verification 4: Non-existent ID queries
    let non_exist_chat = store
        .get("alpha_chat@s.whatsapp.net", "DOES_NOT_EXIST")
        .await
        .unwrap();
    assert!(non_exist_chat.is_none());

    let non_exist_global = store.get("", "DOES_NOT_EXIST").await.unwrap();
    assert!(non_exist_global.is_none());

    // Verification 5: Disk fallback chat filter isolation
    // Evict DISK_ONLY_001 from cache by saving 5,001 messages
    for i in 0..=RECENT_MESSAGES_LIMIT {
        let filler_id = format!("FILLER_{:05}", i);
        let (info_fill, msg_fill) =
            build_test_message(&filler_id, "filler_chat@s.whatsapp.net", "filler payload");
        store.save(&info_fill, &msg_fill).await.unwrap();
    }

    // Wait briefly for background writer to flush
    tokio::time::sleep(Duration::from_millis(250)).await;

    // Now DISK_ONLY_001 is on disk but NOT in recent cache
    let disk_match = store
        .get("disk_chat@s.whatsapp.net", "DISK_ONLY_001")
        .await
        .unwrap();
    assert!(
        disk_match.is_some(),
        "Disk fallback with matching chat must succeed"
    );
    assert_eq!(disk_match.unwrap().id, "DISK_ONLY_001");

    let disk_mismatch = store
        .get("alpha_chat@s.whatsapp.net", "DISK_ONLY_001")
        .await
        .unwrap();
    assert!(
        disk_mismatch.is_none(),
        "Disk fallback with mismatched chat must return None"
    );

    let disk_global = store.get("", "DISK_ONLY_001").await.unwrap();
    assert!(
        disk_global.is_some(),
        "Disk fallback with empty chat filter must succeed"
    );
    assert_eq!(disk_global.unwrap().id, "DISK_ONLY_001");
}

#[tokio::test]
async fn challenge_concurrent_chat_isolation_stress() {
    let guard = AutoCleanupDir::new("conc_isolation").await;
    let store = JsonlStore::new(guard.path());

    const NUM_CHATS: usize = 8;
    const MSGS_PER_CHAT: usize = 100;
    let is_done = Arc::new(AtomicBool::new(false));
    let mismatch_leak_detected = Arc::new(AtomicBool::new(false));
    let successful_hits = Arc::new(AtomicUsize::new(0));

    // Spawn writer tasks, each dedicated to a unique chat
    let mut writer_handles = Vec::new();
    for chat_idx in 0..NUM_CHATS {
        let store_c = store.clone();
        let chat_jid = format!("tenant_{:02}@s.whatsapp.net", chat_idx);

        let handle = tokio::spawn(async move {
            for seq in 0..MSGS_PER_CHAT {
                let id = format!("CHAT_{:02}_SEQ_{:04}", chat_idx, seq);
                let (info, msg) = build_test_message(
                    &id,
                    &chat_jid,
                    &format!("tenant_{} payload {}", chat_idx, seq),
                );
                store_c.save(&info, &msg).await.unwrap();

                if seq % 10 == 0 {
                    tokio::task::yield_now().await;
                }
            }
        });
        writer_handles.push(handle);
    }

    // Spawn reader tasks actively validating chat boundaries
    let mut reader_handles = Vec::new();
    for reader_idx in 0..NUM_CHATS {
        let store_c = store.clone();
        let is_done_c = is_done.clone();
        let leak_flag = mismatch_leak_detected.clone();
        let hits_counter = successful_hits.clone();

        let handle = tokio::spawn(async move {
            let my_chat = format!("tenant_{:02}@s.whatsapp.net", reader_idx);
            let wrong_chat = format!("tenant_{:02}@s.whatsapp.net", (reader_idx + 1) % NUM_CHATS);

            let mut query_idx = 0usize;
            while !is_done_c.load(Ordering::Acquire) || query_idx < 50 {
                let target_seq = query_idx % MSGS_PER_CHAT;
                let target_id = format!("CHAT_{:02}_SEQ_{:04}", reader_idx, target_seq);

                // 1. Query for my message under wrong chat: MUST return None
                if let Ok(Some(leaked_msg)) = store_c.get(&wrong_chat, &target_id).await {
                    leak_flag.store(true, Ordering::SeqCst);
                    panic!(
                        "Leaked message {} to wrong chat {}: entry chat was {}",
                        target_id, wrong_chat, leaked_msg.chat
                    );
                }

                // 2. Query for my message under my chat: if present, must match
                if let Ok(Some(found)) = store_c.get(&my_chat, &target_id).await {
                    assert_eq!(found.chat, my_chat);
                    hits_counter.fetch_add(1, Ordering::Relaxed);
                }

                query_idx += 1;
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        });
        reader_handles.push(handle);
    }

    // Wait for writers to finish
    for h in writer_handles {
        h.await.unwrap();
    }
    is_done.store(true, Ordering::Release);

    // Wait for readers to finish
    for h in reader_handles {
        h.await.unwrap();
    }

    assert!(
        !mismatch_leak_detected.load(Ordering::SeqCst),
        "Chat filter isolation was breached under concurrent load!"
    );

    let hits = successful_hits.load(Ordering::Relaxed);
    assert!(
        hits > 100,
        "Concurrent readers should have recorded substantial cache hits (actual: {})",
        hits
    );
}
