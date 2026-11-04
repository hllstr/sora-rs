// benches/bench_io.rs
// Criterion benchmark suite for I/O operations in sora-rs.
// STRICT: Zero emojis, English only, synthetic in-memory/tempfile data, zero network calls.

use criterion::{Criterion, black_box, criterion_group, criterion_main};
use sora_on_rust::store::types::StoredMessage;
use sora_on_rust::store::{JsonlStore, MessageStore, calculate_disk_usage};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::runtime::Runtime;
use whatsapp_rust::types::message::MessageInfo;
use whatsapp_rust::waproto::whatsapp::Message;

/// RAII temporary directory guard to isolate disk benchmarks and clean up automatically.
struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("sora_bench_io_{}_{}_{}", prefix, pid, id));
        let _ = fs::create_dir_all(&path);
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Helper to generate deterministic synthetic MessageInfo and Message instances.
fn synthetic_message(id: &str, text: &str) -> (MessageInfo, Message) {
    let info = MessageInfo {
        id: id.to_string(),
        timestamp: chrono::Utc::now(),
        push_name: "BenchmarkUser".to_string(),
        source: whatsapp_rust::wacore::types::message::MessageSource {
            chat: "123456789@s.whatsapp.net".parse().unwrap(),
            sender: "123456789@s.whatsapp.net".parse().unwrap(),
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

/// Benchmark 1: bench_jsonl_append_flush
/// Measures the disk append and flush cycle, contrasting per-message flush against buffered writes.
pub fn bench_jsonl_append_flush(c: &mut Criterion) {
    let rt = Runtime::new().unwrap();
    let _guard = rt.enter();

    let mut group = c.benchmark_group("bench_jsonl_append_flush");
    group.measurement_time(Duration::from_secs(5));

    // Sub-benchmark A: JsonlStore::save ingestion throughput (in-memory LRU + async channel send)
    let temp_dir_store = TempDirGuard::new("store_save");
    let store_file = temp_dir_store.path().join("messages.jsonl");
    let store = JsonlStore::new(&store_file);

    let (info, msg) = synthetic_message(
        "BENCH_MSG_001",
        "Synthetic benchmark message content for append flush testing",
    );

    group.bench_function("jsonl_store_save_pipeline", |b| {
        b.to_async(&rt).iter(|| async {
            store.save(black_box(&info), black_box(&msg)).await.unwrap();
        });
    });

    // Sub-benchmark B: Direct file append + flush per message (baseline background writer pattern)
    let temp_dir_direct = TempDirGuard::new("direct_append");
    let direct_file = temp_dir_direct.path().join("direct.jsonl");
    let stored = StoredMessage::from_inbound(&info, &msg);
    let serialized_line = format!("{}\n", serde_json::to_string(&stored).unwrap());
    let line_bytes = serialized_line.as_bytes();

    let mut direct_handle = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&direct_file)
        .unwrap();

    group.bench_function("direct_append_and_flush_per_message", |b| {
        b.iter(|| {
            direct_handle.write_all(black_box(line_bytes)).unwrap();
            direct_handle.flush().unwrap();
        });
    });

    // Sub-benchmark C: Batched buffered file write without per-message flush (optimization target)
    let temp_dir_batched = TempDirGuard::new("batched_append");
    let batched_file = temp_dir_batched.path().join("batched.jsonl");
    let mut batched_handle = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&batched_file)
        .unwrap();

    group.bench_function("batched_append_without_per_message_flush", |b| {
        b.iter(|| {
            batched_handle.write_all(black_box(line_bytes)).unwrap();
        });
    });

    group.finish();
}

/// Benchmark 2: bench_jsonl_search_scan
/// Measures reverse linear search scanning over a populated JSONL file (5,000 synthetic entries).
pub fn bench_jsonl_search_scan(c: &mut Criterion) {
    let rt = Runtime::new().unwrap();
    let _guard = rt.enter();

    let temp_dir = TempDirGuard::new("search_scan");
    let file_path = temp_dir.path().join("messages.jsonl");

    const NUM_MESSAGES: usize = 5_000;
    {
        let mut file = File::create(&file_path).unwrap();
        for i in 0..NUM_MESSAGES {
            let text = match i {
                10 => "Target keyword alpha at top of file oldest record",
                2500 => "Target keyword beta in middle of file",
                4990 => "Target keyword gamma at bottom of file newest record",
                _ => "Standard conversational text payload without any target keywords",
            };
            let (info, msg) = synthetic_message(&format!("MSG_{:05}", i), text);
            let stored = StoredMessage::from_inbound(&info, &msg);
            let line = serde_json::to_string(&stored).unwrap();
            writeln!(file, "{}", line).unwrap();
        }
    }

    let store = JsonlStore::new(&file_path);

    let mut group = c.benchmark_group("bench_jsonl_search_scan");
    group.measurement_time(Duration::from_secs(5));

    // Case 1: Match at bottom (recent message - fast hit during reverse iteration)
    group.bench_function("search_recent_match", |b| {
        b.to_async(&rt).iter(|| async {
            let res = store.search(black_box("gamma"), None, 1).await.unwrap();
            black_box(res);
        });
    });

    // Case 2: Match in middle of file
    group.bench_function("search_middle_match", |b| {
        b.to_async(&rt).iter(|| async {
            let res = store.search(black_box("beta"), None, 1).await.unwrap();
            black_box(res);
        });
    });

    // Case 3: Match at top (oldest message - requires reading nearly all lines backwards)
    group.bench_function("search_oldest_match", |b| {
        b.to_async(&rt).iter(|| async {
            let res = store.search(black_box("alpha"), None, 1).await.unwrap();
            black_box(res);
        });
    });

    // Case 4: Complete miss (worst-case full file scan and JSON rejection)
    group.bench_function("search_miss_full_scan", |b| {
        b.to_async(&rt).iter(|| async {
            let res = store
                .search(black_box("nonexistent_needle_token"), None, 1)
                .await
                .unwrap();
            black_box(res);
        });
    });

    group.finish();
}

/// Benchmark 3: bench_disk_usage_line_count
/// Measures disk metadata queries and line counting over 5,000 JSONL lines and 50 media files.
pub fn bench_disk_usage_line_count(c: &mut Criterion) {
    let temp_dir = TempDirGuard::new("disk_usage");
    let store_file = temp_dir.path().join("messages.jsonl");
    let media_dir = temp_dir.path().join("media");
    fs::create_dir_all(&media_dir).unwrap();

    const LINE_COUNT: usize = 5_000;
    {
        let mut file = File::create(&store_file).unwrap();
        let sample_line = r#"{"id":"MSG_001","chat":"123@s.whatsapp.net","sender":"123@s.whatsapp.net","push_name":"User","timestamp":1700000000,"message_type":"conversation","text":"Sample message line content"}"#;
        for _ in 0..LINE_COUNT {
            writeln!(file, "{}", sample_line).unwrap();
        }
    }

    // Populate media directory with 50 synthetic 10KB files
    for i in 0..50 {
        let media_file = media_dir.join(format!("media_{:03}.jpg", i));
        fs::write(media_file, vec![0u8; 10240]).unwrap();
    }

    let mut group = c.benchmark_group("bench_disk_usage_line_count");
    group.measurement_time(Duration::from_secs(5));

    // Full calculate_disk_usage function benchmark (production entry point)
    group.bench_function("calculate_disk_usage_production", |b| {
        b.iter(|| {
            let usage = calculate_disk_usage(black_box(&store_file), black_box(&media_dir));
            black_box(usage);
        });
    });

    // Microbenchmark: BufReader::lines().count() (baseline implementation allocating String per line)
    group.bench_function("lines_count_bufreader_allocating", |b| {
        b.iter(|| {
            let file = File::open(&store_file).unwrap();
            let reader = BufReader::new(file);
            let count = reader.lines().count();
            black_box(count);
        });
    });

    // Microbenchmark: Zero-allocation byte buffer newline scan (target optimization)
    group.bench_function("lines_count_zero_alloc_bytescan", |b| {
        b.iter(|| {
            use std::io::Read;
            let mut file = File::open(&store_file).unwrap();
            let mut buffer = [0u8; 16384];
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
            black_box(count);
        });
    });

    group.finish();
}

criterion_group!(
    benches,
    bench_jsonl_append_flush,
    bench_jsonl_search_scan,
    bench_disk_usage_line_count
);
criterion_main!(benches);
