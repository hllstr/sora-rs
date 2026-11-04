pub mod reader;
pub mod types;

use async_trait::async_trait;
use dashmap::DashMap;
use std::collections::VecDeque;
use std::io::IoSlice;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::fs::OpenOptions;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use whatsapp_rust::types::message::MessageInfo;
use whatsapp_rust::waproto::whatsapp::Message;

pub use types::StoredMessage;

const RECENT_MESSAGES_LIMIT: usize = 5_000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoreDiskUsage {
    pub messages_file_size: u64,
    pub messages_count: usize,
    pub media_files_count: usize,
    pub media_total_size: u64,
    pub total_size: u64,
}

impl StoreDiskUsage {
    pub fn format_messages_size(&self) -> String {
        format_bytes(self.messages_file_size)
    }

    pub fn format_media_size(&self) -> String {
        format_bytes(self.media_total_size)
    }

    pub fn format_total_size(&self) -> String {
        format_bytes(self.total_size)
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * 1024;
    const GB: u64 = 1024 * 1024 * 1024;

    if bytes >= GB {
        format!("{:.2} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.2} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.2} KB", bytes as f64 / KB as f64)
    } else {
        format!("{} B", bytes)
    }
}

pub fn calculate_disk_usage(
    store_file: &std::path::Path,
    media_dir: &std::path::Path,
) -> StoreDiskUsage {
    let mut usage = StoreDiskUsage::default();

    if let Ok(meta) = std::fs::metadata(store_file)
        && meta.is_file()
    {
        usage.messages_file_size = meta.len();
        if let Ok(mut file) = std::fs::File::open(store_file) {
            use std::io::Read;
            let mut buffer = [0u8; 65536];
            let mut count = 0usize;
            while let Ok(bytes_read) = file.read(&mut buffer) {
                if bytes_read == 0 {
                    break;
                }
                count += buffer[..bytes_read]
                    .iter()
                    .filter(|&&byte| byte == b'\n')
                    .count();
            }
            usage.messages_count = count;
        }
    }

    if let Ok(entries) = std::fs::read_dir(media_dir) {
        for entry in entries.flatten() {
            if let Ok(meta) = entry.metadata()
                && meta.is_file()
            {
                usage.media_files_count += 1;
                usage.media_total_size += meta.len();
            }
        }
    }

    usage.total_size = usage.messages_file_size + usage.media_total_size;
    usage
}

#[async_trait]
pub trait MessageStore: Send + Sync {
    async fn save(&self, info: &MessageInfo, msg: &Message) -> anyhow::Result<()>;
    async fn get(&self, chat: &str, id: &str) -> anyhow::Result<Option<StoredMessage>>;
    async fn update_local_path(&self, id: &str, local_path: &str) -> anyhow::Result<()>;
    async fn search(
        &self,
        query: &str,
        chat: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<StoredMessage>>;
    async fn disk_usage(&self) -> anyhow::Result<StoreDiskUsage>;
}

#[derive(Clone)]
pub struct JsonlStore {
    path: PathBuf,
    recent: Arc<DashMap<String, StoredMessage>>,
    recent_order: Arc<Mutex<VecDeque<String>>>,
    write_tx: mpsc::Sender<String>,
}

async fn write_all_vectored<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    mut slices: &mut [IoSlice<'_>],
) -> std::io::Result<()> {
    while !slices.is_empty() {
        let n = writer.write_vectored(slices).await?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "failed to write whole buffer",
            ));
        }
        IoSlice::advance_slices(&mut slices, n);
    }
    Ok(())
}

impl JsonlStore {
    pub fn new(path: impl Into<PathBuf>) -> Arc<Self> {
        let path = path.into();
        let recent = Arc::new(DashMap::new());
        let recent_order = Arc::new(Mutex::new(VecDeque::new()));
        let (write_tx, mut write_rx) = mpsc::channel::<String>(4096);

        // Pre-warm the cache from the existing file if it exists
        if path.exists()
            && let Ok(mut file) = std::fs::File::open(&path)
            && let Ok(meta) = file.metadata()
        {
            let file_len = meta.len();
            if file_len > 0 {
                let mut order = recent_order.lock().unwrap();
                let _ = reader::read_lines_reverse(&mut file, file_len, |line| {
                    if line.is_empty() {
                        return std::ops::ControlFlow::Continue(());
                    }
                    if let Ok(stored) = serde_json::from_str::<StoredMessage>(line)
                        && !recent.contains_key(&stored.id)
                    {
                        order.push_front(stored.id.clone());
                        recent.insert(stored.id.clone(), stored);
                        if order.len() >= RECENT_MESSAGES_LIMIT {
                            return std::ops::ControlFlow::Break(());
                        }
                    }
                    std::ops::ControlFlow::Continue(())
                });
            }
        }

        let write_path = path.clone();
        tokio::spawn(async move {
            if let Some(parent) = write_path.parent()
                && !parent.exists()
            {
                let _ = tokio::fs::create_dir_all(parent).await;
            }

            let file_res = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&write_path)
                .await;

            let mut file = match file_res {
                Ok(f) => f,
                Err(e) => {
                    crate::logger::error("store", format!("failed to open store file: {}", e));
                    return;
                }
            };

            let mut batch = Vec::with_capacity(64);
            while let Some(line) = write_rx.recv().await {
                batch.push(line);
                while batch.len() < 64
                    && let Ok(next) = write_rx.try_recv()
                {
                    batch.push(next);
                }

                let mut slices = Vec::with_capacity(batch.len() * 2);
                for l in &batch {
                    slices.push(IoSlice::new(l.as_bytes()));
                    slices.push(IoSlice::new(b"\n"));
                }

                if let Err(e) = write_all_vectored(&mut file, &mut slices[..]).await {
                    crate::logger::error("store", format!("failed to write store lines: {}", e));
                }

                batch.clear();

                if write_rx.is_empty() {
                    let _ = file.flush().await;
                }
            }
            let _ = file.flush().await;
        });

        Arc::new(Self {
            path,
            recent,
            recent_order,
            write_tx,
        })
    }
}

#[async_trait]
impl MessageStore for JsonlStore {
    async fn save(&self, info: &MessageInfo, msg: &Message) -> anyhow::Result<()> {
        let stored = StoredMessage::from_inbound(info, msg);
        let json_line = serde_json::to_string(&stored)?;

        // Update in-memory LRU cache immediately under order lock to guarantee
        // strict synchronization between cache capacity and FIFO deque ordering.
        {
            let mut order = self.recent_order.lock().unwrap();
            let is_update = self.recent.contains_key(&stored.id);
            if is_update {
                if let Some(pos) = order.iter().position(|id| id == &stored.id) {
                    order.remove(pos);
                }
            } else if order.len() >= RECENT_MESSAGES_LIMIT
                && let Some(old_id) = order.pop_front()
            {
                self.recent.remove(&old_id);
            }
            order.push_back(stored.id.clone());
            self.recent.insert(stored.id.clone(), stored);
        }

        // Asynchronously stream line to dedicated background file writer
        self.write_tx
            .send(json_line)
            .await
            .map_err(|e| anyhow::anyhow!("store write channel closed: {}", e))?;

        Ok(())
    }

    async fn get(&self, chat: &str, id: &str) -> anyhow::Result<Option<StoredMessage>> {
        // Fast path: check in-memory LRU cache (sub-microsecond)
        if let Some(entry) = self.recent.get(id) {
            if chat.is_empty() || entry.chat == chat {
                return Ok(Some(entry.clone()));
            }
            return Ok(None);
        }

        // Slow fallback: message is older than 5,000 entries, scan disk
        if !self.path.exists() {
            return Ok(None);
        }

        let store_path = self.path.clone();
        let target_chat = chat.to_string();
        let target_id = id.to_string();

        tokio::task::spawn_blocking(move || -> anyhow::Result<Option<StoredMessage>> {
            let mut file = match std::fs::File::open(&store_path) {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e.into()),
            };
            let meta = file.metadata()?;
            let file_len = meta.len();
            if file_len == 0 {
                return Ok(None);
            }

            let search_pattern = format!("\"id\":\"{}\"", target_id);
            let mut matched = None;

            reader::read_lines_reverse(&mut file, file_len, |line| {
                if line.contains(&search_pattern) {
                    match serde_json::from_str::<StoredMessage>(line) {
                        Ok(msg) => {
                            if msg.id == target_id
                                && (target_chat.is_empty() || msg.chat == target_chat)
                            {
                                matched = Some(msg);
                                return std::ops::ControlFlow::Break(());
                            }
                        }
                        Err(e) => {
                            crate::logger::error(
                                "store",
                                format!(
                                    "Failed to parse stored message line for {}: {}",
                                    target_id, e
                                ),
                            );
                        }
                    }
                }
                std::ops::ControlFlow::Continue(())
            })?;

            Ok(matched)
        })
        .await?
    }

    async fn update_local_path(&self, id: &str, local_path: &str) -> anyhow::Result<()> {
        // Fast path: update in-memory LRU cache
        if let Some(mut entry) = self.recent.get_mut(id)
            && let Some(media) = entry.media.as_mut()
        {
            media.local_path = Some(local_path.to_string());
        }
        Ok(())
    }

    async fn search(
        &self,
        query: &str,
        chat: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<StoredMessage>> {
        let q = query.trim().to_lowercase();
        if q.is_empty() || !self.path.exists() {
            return Ok(Vec::new());
        }

        let store_path = self.path.clone();
        let target_chat = chat.map(|c| c.to_string());

        tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<StoredMessage>> {
            let mut file = match std::fs::File::open(&store_path) {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
                Err(e) => return Err(e.into()),
            };
            let meta = file.metadata()?;
            let file_len = meta.len();
            if file_len == 0 {
                return Ok(Vec::new());
            }

            let mut results = Vec::new();

            reader::read_lines_reverse(&mut file, file_len, |line| {
                if line.is_empty() {
                    return std::ops::ControlFlow::Continue(());
                }

                // Fast rejection: zero-allocation case-insensitive check on raw JSON line
                if !reader::contains_ignore_case(line, &q) {
                    return std::ops::ControlFlow::Continue(());
                }

                let Ok(msg) = serde_json::from_str::<StoredMessage>(line) else {
                    return std::ops::ControlFlow::Continue(());
                };

                if let Some(target) = &target_chat
                    && !target.is_empty()
                    && msg.chat != *target
                {
                    return std::ops::ControlFlow::Continue(());
                }

                let mut matched = false;
                if msg.id.eq_ignore_ascii_case(&q) || reader::contains_ignore_case(&msg.id, &q) {
                    matched = true;
                } else if let Some(text) = &msg.text
                    && reader::contains_ignore_case(text, &q)
                {
                    matched = true;
                }

                if !matched
                    && let Some(media) = &msg.media
                    && let Some(caption) = &media.caption
                    && reader::contains_ignore_case(caption, &q)
                {
                    matched = true;
                }

                if !matched
                    && let Some(reaction) = &msg.reaction
                    && let Some(text) = &reaction.text
                    && reader::contains_ignore_case(text, &q)
                {
                    matched = true;
                }

                if !matched
                    && (reader::contains_ignore_case(&msg.sender, &q)
                        || reader::contains_ignore_case(&msg.push_name, &q)
                        || reader::contains_ignore_case(&msg.message_type, &q))
                {
                    matched = true;
                }

                if matched {
                    results.push(msg);
                    if results.len() >= limit {
                        return std::ops::ControlFlow::Break(());
                    }
                }

                std::ops::ControlFlow::Continue(())
            })?;

            Ok(results)
        })
        .await?
    }

    async fn disk_usage(&self) -> anyhow::Result<StoreDiskUsage> {
        let store_path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let media_dir = store_path
                .parent()
                .unwrap_or_else(|| std::path::Path::new("database/store"))
                .join("media");
            Ok(calculate_disk_usage(&store_path, &media_dir))
        })
        .await?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::fs;

    #[test]
    fn test_format_bytes() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1024), "1.00 KB");
        assert_eq!(format_bytes(1536), "1.50 KB");
        assert_eq!(format_bytes(1048576), "1.00 MB");
        assert_eq!(format_bytes(1073741824), "1.00 GB");
    }

    #[test]
    fn test_calculate_disk_usage() {
        let temp_dir =
            std::env::temp_dir().join(format!("sora_disk_test_{}", rand::random::<u32>()));
        let store_file = temp_dir.join("messages.jsonl");
        let media_dir = temp_dir.join("media");

        std::fs::create_dir_all(&media_dir).unwrap();
        std::fs::write(&store_file, "line 1\nline 2\nline 3\n").unwrap();
        std::fs::write(media_dir.join("media1.jpg"), "12345").unwrap();
        std::fs::write(media_dir.join("media2.jpg"), "1234567890").unwrap();

        let usage = calculate_disk_usage(&store_file, &media_dir);
        assert_eq!(usage.messages_count, 3);
        assert_eq!(usage.messages_file_size, 21);
        assert_eq!(usage.media_files_count, 2);
        assert_eq!(usage.media_total_size, 15);
        assert_eq!(usage.total_size, 36);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[tokio::test]
    async fn test_jsonl_store_append() {
        let temp_dir = std::env::temp_dir().join(format!("sora_test_{}", rand::random::<u32>()));
        let temp_file = temp_dir.join("test_messages.jsonl");

        let store = JsonlStore::new(&temp_file);

        let info = MessageInfo {
            id: "MSG001".into(),
            timestamp: chrono::Utc::now(),
            push_name: "TestUser".to_string(),
            source: whatsapp_rust::wacore::types::message::MessageSource {
                chat: "12345@s.whatsapp.net".parse().unwrap(),
                sender: "12345@s.whatsapp.net".parse().unwrap(),
                ..Default::default()
            },
            ..Default::default()
        };

        let msg = Message {
            conversation: Some("Testing Store".to_string()),
            ..Default::default()
        };

        store.save(&info, &msg).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        assert!(temp_file.exists());
        let content = fs::read_to_string(&temp_file).await.unwrap();
        assert!(content.contains("\"id\":\"MSG001\""));
        assert!(content.contains("\"text\":\"Testing Store\""));

        let retrieved = store.get("12345@s.whatsapp.net", "MSG001").await.unwrap();
        assert!(retrieved.is_some());
        assert_eq!(retrieved.unwrap().text.as_deref(), Some("Testing Store"));

        let _ = fs::remove_dir_all(&temp_dir).await;
    }

    #[tokio::test]
    async fn test_jsonl_store_get_with_context_without_mentioned_jid() {
        let temp_dir =
            std::env::temp_dir().join(format!("sora_test_ctx_{}", rand::random::<u32>()));
        let temp_file = temp_dir.join("test_messages.jsonl");

        let raw_line = r#"{"id":"TEST_CTX_01","chat":"184791018266736@lid","sender":"184791018266736:70@lid","push_name":"User","timestamp":1793254636,"message_type":"text","text":"hello","context":{"expiration":86400}}"#;
        fs::create_dir_all(&temp_dir).await.unwrap();
        fs::write(&temp_file, format!("{}\n", raw_line))
            .await
            .unwrap();

        let store = JsonlStore::new(&temp_file);
        // Verify mismatched chat filter returns None
        let mismatch = store
            .get("246591822819514@lid", "TEST_CTX_01")
            .await
            .unwrap();
        assert!(mismatch.is_none());

        // Query with matching chat LID verifies context deserialization without mentioned_jid
        let retrieved = store
            .get("184791018266736@lid", "TEST_CTX_01")
            .await
            .unwrap();
        assert!(retrieved.is_some());
        let msg = retrieved.unwrap();
        assert_eq!(msg.id, "TEST_CTX_01");
        assert_eq!(msg.text.as_deref(), Some("hello"));
        assert!(msg.context.is_some());

        let _ = fs::remove_dir_all(&temp_dir).await;
    }

    #[tokio::test]
    async fn test_jsonl_store_search() {
        let temp_dir =
            std::env::temp_dir().join(format!("sora_search_test_{}", rand::random::<u32>()));
        let temp_file = temp_dir.join("test_messages.jsonl");

        let line1 = r#"{"id":"MSG_001","chat":"111@s.whatsapp.net","sender":"111@s.whatsapp.net","push_name":"Alice","timestamp":1000,"message_type":"text","text":"Important invoice details"}"#;
        let line2 = r#"{"id":"MSG_002","chat":"222@s.whatsapp.net","sender":"222@s.whatsapp.net","push_name":"Bob","timestamp":2000,"message_type":"text","text":"Hello world"}"#;
        let line3 = r#"{"id":"MSG_003","chat":"111@s.whatsapp.net","sender":"111@s.whatsapp.net","push_name":"Alice","timestamp":3000,"message_type":"image","media":{"caption":"Another invoice photo"}}"#;

        fs::create_dir_all(&temp_dir).await.unwrap();
        fs::write(&temp_file, format!("{}\n{}\n{}\n", line1, line2, line3))
            .await
            .unwrap();

        let store = JsonlStore::new(&temp_file);

        // Search text case-insensitive
        let res = store.search("invoice", None, 10).await.unwrap();
        assert_eq!(res.len(), 2);
        // Latest first: line 3 was added after line 1
        assert_eq!(res[0].id, "MSG_003");
        assert_eq!(res[1].id, "MSG_001");

        // Search with chat filter
        let res_chat = store
            .search("hello", Some("111@s.whatsapp.net"), 10)
            .await
            .unwrap();
        assert_eq!(res_chat.len(), 0);

        let res_chat2 = store
            .search("hello", Some("222@s.whatsapp.net"), 10)
            .await
            .unwrap();
        assert_eq!(res_chat2.len(), 1);
        assert_eq!(res_chat2[0].id, "MSG_002");

        // Search by ID
        let res_id = store.search("msg_002", None, 10).await.unwrap();
        assert_eq!(res_id.len(), 1);
        assert_eq!(res_id[0].id, "MSG_002");

        // Search with limit
        let res_limit = store.search("invoice", None, 1).await.unwrap();
        assert_eq!(res_limit.len(), 1);
        assert_eq!(res_limit[0].id, "MSG_003");

        let _ = fs::remove_dir_all(&temp_dir).await;
    }

    #[tokio::test]
    async fn test_jsonl_store_in_memory_cache_hit_and_update() {
        let temp_dir =
            std::env::temp_dir().join(format!("sora_lru_test_{}", rand::random::<u32>()));
        let temp_file = temp_dir.join("test_messages.jsonl");

        let store = JsonlStore::new(&temp_file);

        let info = MessageInfo {
            id: "LRU_001".into(),
            timestamp: chrono::Utc::now(),
            push_name: "CacheUser".to_string(),
            source: whatsapp_rust::wacore::types::message::MessageSource {
                chat: "999@s.whatsapp.net".parse().unwrap(),
                sender: "999@s.whatsapp.net".parse().unwrap(),
                ..Default::default()
            },
            ..Default::default()
        };

        let msg = Message {
            conversation: Some("Cached Content".to_string()),
            ..Default::default()
        };

        store.save(&info, &msg).await.unwrap();

        // Immediate retrieval hits in-memory cache directly
        let cached = store.get("999@s.whatsapp.net", "LRU_001").await.unwrap();
        assert!(cached.is_some());
        assert_eq!(cached.unwrap().text.as_deref(), Some("Cached Content"));

        // Update local path in-memory
        store
            .update_local_path("LRU_001", "database/store/media/LRU_001.jpg")
            .await
            .unwrap();
        let updated = store.get("999@s.whatsapp.net", "LRU_001").await.unwrap();
        assert!(updated.is_some());

        let _ = fs::remove_dir_all(&temp_dir).await;
    }

    #[tokio::test]
    async fn test_prewarm_eviction_order() {
        let temp_dir =
            std::env::temp_dir().join(format!("sora_prewarm_test_{}", rand::random::<u32>()));
        let temp_file = temp_dir.join("test_messages.jsonl");
        fs::create_dir_all(&temp_dir).await.unwrap();

        // Write RECENT_MESSAGES_LIMIT (5,000) messages chronologically:
        // PRE_00000 is the oldest message, PRE_04999 is the newest message.
        let mut buffer = Vec::with_capacity(RECENT_MESSAGES_LIMIT * 128);
        for i in 0..RECENT_MESSAGES_LIMIT {
            let line = format!(
                r#"{{"id":"PRE_{:05}","chat":"111@s.whatsapp.net","sender":"111@s.whatsapp.net","push_name":"User","timestamp":{},"message_type":"text","text":"msg_{}"}}"#,
                i,
                1000 + i,
                i
            );
            buffer.extend_from_slice(line.as_bytes());
            buffer.push(b'\n');
        }
        fs::write(&temp_file, &buffer).await.unwrap();

        // Initialize JsonlStore; it will pre-warm cache from file
        let store = JsonlStore::new(&temp_file);

        // Verify all 5,000 pre-warmed messages are initially in cache
        assert_eq!(store.recent.len(), RECENT_MESSAGES_LIMIT);
        assert!(store.recent.contains_key("PRE_00000"));
        assert!(store.recent.contains_key("PRE_04999"));

        // Verify deque eviction order: front is oldest (index 0), back is newest
        {
            let order = store.recent_order.lock().unwrap();
            assert_eq!(order.front().map(|s| s.as_str()), Some("PRE_00000"));
            assert_eq!(order.back().map(|s| s.as_str()), Some("PRE_04999"));
        }

        // Save a new message beyond the limit
        let info = MessageInfo {
            id: "NEW_05000".into(),
            timestamp: chrono::Utc::now(),
            push_name: "NewUser".to_string(),
            source: whatsapp_rust::wacore::types::message::MessageSource {
                chat: "111@s.whatsapp.net".parse().unwrap(),
                sender: "111@s.whatsapp.net".parse().unwrap(),
                ..Default::default()
            },
            ..Default::default()
        };
        let msg = Message {
            conversation: Some("New Message Content".to_string()),
            ..Default::default()
        };

        store.save(&info, &msg).await.unwrap();

        // Eviction must remove the oldest pre-warmed message (PRE_00000), NOT the newest (PRE_04999)
        assert!(
            !store.recent.contains_key("PRE_00000"),
            "Oldest pre-warmed message must be evicted"
        );
        assert!(
            store.recent.contains_key("PRE_04999"),
            "Newest pre-warmed message must remain cached"
        );
        assert!(
            store.recent.contains_key("NEW_05000"),
            "Newly saved message must be present in cache"
        );
        assert_eq!(store.recent.len(), RECENT_MESSAGES_LIMIT);

        let _ = fs::remove_dir_all(&temp_dir).await;
    }

    #[tokio::test]
    async fn test_jsonl_store_get_chat_filter_mismatch() {
        let temp_dir =
            std::env::temp_dir().join(format!("sora_mismatch_test_{}", rand::random::<u32>()));
        let temp_file = temp_dir.join("test_messages.jsonl");

        let store = JsonlStore::new(&temp_file);

        let info = MessageInfo {
            id: "CHAT_MISMATCH_001".into(),
            timestamp: chrono::Utc::now(),
            push_name: "FilterUser".to_string(),
            source: whatsapp_rust::wacore::types::message::MessageSource {
                chat: "target_chat@s.whatsapp.net".parse().unwrap(),
                sender: "sender@s.whatsapp.net".parse().unwrap(),
                ..Default::default()
            },
            ..Default::default()
        };

        let msg = Message {
            conversation: Some("Filtered Content".to_string()),
            ..Default::default()
        };

        store.save(&info, &msg).await.unwrap();

        // 1. Entry is definitely in memory cache
        assert!(store.recent.contains_key("CHAT_MISMATCH_001"));

        // 2. Matching chat returns Ok(Some(entry))
        let hit = store
            .get("target_chat@s.whatsapp.net", "CHAT_MISMATCH_001")
            .await
            .unwrap();
        assert!(hit.is_some());
        assert_eq!(hit.unwrap().text.as_deref(), Some("Filtered Content"));

        // 3. Empty chat filter returns Ok(Some(entry)) (global lookup by ID)
        let global_hit = store.get("", "CHAT_MISMATCH_001").await.unwrap();
        assert!(global_hit.is_some());
        assert_eq!(
            global_hit.unwrap().text.as_deref(),
            Some("Filtered Content")
        );

        // 4. Mismatched chat filter MUST return Ok(None) even though entry is cached
        let mismatch = store
            .get("other_chat@s.whatsapp.net", "CHAT_MISMATCH_001")
            .await
            .unwrap();
        assert!(
            mismatch.is_none(),
            "Mismatched chat filter must return None on cached entry"
        );

        let _ = fs::remove_dir_all(&temp_dir).await;
    }

    #[tokio::test]
    async fn test_jsonl_store_disk_fallback_chat_isolation() {
        let temp_dir =
            std::env::temp_dir().join(format!("sora_disk_isolation_{}", rand::random::<u32>()));
        let temp_file = temp_dir.join("test_messages.jsonl");

        let store = JsonlStore::new(&temp_file);

        let info = MessageInfo {
            id: "DISK_TEST_001".into(),
            timestamp: chrono::Utc::now(),
            push_name: "DiskUser".to_string(),
            source: whatsapp_rust::wacore::types::message::MessageSource {
                chat: "secret_chat@s.whatsapp.net".parse().unwrap(),
                sender: "sender@s.whatsapp.net".parse().unwrap(),
                ..Default::default()
            },
            ..Default::default()
        };

        let msg = Message {
            conversation: Some("Secret disk content".to_string()),
            ..Default::default()
        };

        store.save(&info, &msg).await.unwrap();

        // Wait for background disk flush
        tokio::time::sleep(tokio::time::Duration::from_millis(150)).await;

        // Evict from in-memory cache directly to force disk fallback
        store.recent.remove("DISK_TEST_001");
        assert!(!store.recent.contains_key("DISK_TEST_001"));

        // 1. Matching chat via disk fallback returns Some(msg)
        let hit = store
            .get("secret_chat@s.whatsapp.net", "DISK_TEST_001")
            .await
            .unwrap();
        assert!(hit.is_some());
        assert_eq!(hit.unwrap().text.as_deref(), Some("Secret disk content"));

        // 2. Empty chat via disk fallback returns Some(msg)
        let global_hit = store.get("", "DISK_TEST_001").await.unwrap();
        assert!(global_hit.is_some());
        assert_eq!(
            global_hit.unwrap().text.as_deref(),
            Some("Secret disk content")
        );

        // 3. Mismatched chat via disk fallback MUST return None (strict tenant isolation)
        let mismatch = store
            .get("other_chat@s.whatsapp.net", "DISK_TEST_001")
            .await
            .unwrap();
        assert!(
            mismatch.is_none(),
            "Disk fallback MUST return None on chat mismatch"
        );

        let _ = fs::remove_dir_all(&temp_dir).await;
    }

    #[tokio::test]
    async fn test_jsonl_store_save_duplicate_id_recency_and_no_underflow() {
        let temp_dir =
            std::env::temp_dir().join(format!("sora_dup_id_test_{}", rand::random::<u32>()));
        let temp_file = temp_dir.join("test_messages.jsonl");

        let store = JsonlStore::new(&temp_file);

        let make_msg = |id: &str, text: &str| -> (MessageInfo, Message) {
            let info = MessageInfo {
                id: id.into(),
                timestamp: chrono::Utc::now(),
                push_name: "DupUser".to_string(),
                source: whatsapp_rust::wacore::types::message::MessageSource {
                    chat: "dup_chat@s.whatsapp.net".parse().unwrap(),
                    sender: "sender@s.whatsapp.net".parse().unwrap(),
                    ..Default::default()
                },
                ..Default::default()
            };
            let msg = Message {
                conversation: Some(text.to_string()),
                ..Default::default()
            };
            (info, msg)
        };

        // 1. Save original DUP_001
        let (info, msg) = make_msg("DUP_001", "original content");
        store.save(&info, &msg).await.unwrap();

        // 2. Ingest 4,999 distinct filler messages
        for i in 0..4_999 {
            let id = format!("FILL_{:04}", i);
            let (info_fill, msg_fill) = make_msg(&id, "filler");
            store.save(&info_fill, &msg_fill).await.unwrap();
        }

        assert_eq!(store.recent.len(), RECENT_MESSAGES_LIMIT);
        assert_eq!(
            store.recent_order.lock().unwrap().len(),
            RECENT_MESSAGES_LIMIT
        );

        // 3. Update DUP_001 with new content
        let (info_upd, msg_upd) = make_msg("DUP_001", "updated content");
        store.save(&info_upd, &msg_upd).await.unwrap();

        // Both cache map and order deque must stay strictly bounded and equal
        assert_eq!(store.recent.len(), RECENT_MESSAGES_LIMIT);
        assert_eq!(
            store.recent_order.lock().unwrap().len(),
            RECENT_MESSAGES_LIMIT
        );

        // 4. Ingest 1 additional new message, pushing the oldest FILL message out
        let (info_new, msg_new) = make_msg("FILL_EXTRA", "extra filler");
        store.save(&info_new, &msg_new).await.unwrap();

        assert_eq!(store.recent.len(), RECENT_MESSAGES_LIMIT);
        assert_eq!(
            store.recent_order.lock().unwrap().len(),
            RECENT_MESSAGES_LIMIT
        );

        // 5. DUP_001 was moved to MRU position upon update, so it MUST remain cached with updated content
        let hit = store
            .get("dup_chat@s.whatsapp.net", "DUP_001")
            .await
            .unwrap();
        assert!(
            hit.is_some(),
            "Updated duplicate message ID must remain cached at MRU position"
        );
        assert_eq!(
            hit.unwrap().text.as_deref(),
            Some("updated content"),
            "Cached content must be updated"
        );

        // FILL_0000 was the oldest after DUP_001 was updated to MRU, so FILL_0000 is now evicted from cache
        assert!(!store.recent.contains_key("FILL_0000"));

        let _ = fs::remove_dir_all(&temp_dir).await;
    }
}
