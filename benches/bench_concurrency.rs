// benches/bench_concurrency.rs
// Criterion concurrency benchmark suite for sora-rs.
// STRICT: Zero emojis, English only, synthetic in-memory/tempfile data, zero network calls.

use criterion::{Criterion, Throughput, black_box, criterion_group, criterion_main};
use sora_on_rust::commands::cmd::COMMAND_MAP;
use sora_on_rust::config::{
    AppConfig, AutoreadMode, BotMode, PairingMethod, WaLogLevel, WarmupMode,
};
use sora_on_rust::state::AppState;
use sora_on_rust::store::{JsonlStore, MessageStore};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Barrier};
use std::time::Duration;
use tokio::runtime::Runtime;
use whatsapp_rust::types::message::MessageInfo;
use whatsapp_rust::waproto::whatsapp::Message;

/// RAII guard to create and cleanly remove temporary benchmark directories.
struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("sora_bench_conc_{}_{}_{}", prefix, pid, id));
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

/// Persistent worker barrier pool to eliminate thread creation overhead during measurements.
struct BarrierPool {
    start_barrier: Arc<Barrier>,
    done_barrier: Arc<Barrier>,
    stop_flag: Arc<AtomicBool>,
    handles: Vec<std::thread::JoinHandle<()>>,
}

impl BarrierPool {
    fn new<F>(num_threads: usize, mut worker_factory: F) -> Self
    where
        F: FnMut(usize, Arc<Barrier>, Arc<Barrier>, Arc<AtomicBool>) -> std::thread::JoinHandle<()>,
    {
        let start_barrier = Arc::new(Barrier::new(num_threads + 1));
        let done_barrier = Arc::new(Barrier::new(num_threads + 1));
        let stop_flag = Arc::new(AtomicBool::new(false));

        let mut handles = Vec::with_capacity(num_threads);
        for worker_id in 0..num_threads {
            handles.push(worker_factory(
                worker_id,
                Arc::clone(&start_barrier),
                Arc::clone(&done_barrier),
                Arc::clone(&stop_flag),
            ));
        }

        Self {
            start_barrier,
            done_barrier,
            stop_flag,
            handles,
        }
    }

    #[inline]
    fn trigger_and_wait(&self) {
        self.start_barrier.wait();
        self.done_barrier.wait();
    }
}

impl Drop for BarrierPool {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        self.start_barrier.wait();
        for handle in self.handles.drain(..) {
            let _ = handle.join();
        }
    }
}

/// Helper to generate a baseline AppConfig with in-memory settings and zero network dependencies.
fn create_benchmark_config() -> Arc<AppConfig> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    Arc::new(AppConfig {
        prefixes: vec!["!".to_string(), ".".to_string(), "/".to_string()],
        session_path: "temp/bench_session.db".to_string(),
        custom_code: "1234".to_string(),
        mode: BotMode::Public,
        warmup: WarmupMode::Normal,
        autoread: AutoreadMode::All,
        pairing: PairingMethod::Qr,
        show_online: true,
        store: false,
        antidelete_target: "owner".to_string(),
        antiviewonce_target: "owner".to_string(),
        auto_rvo: true,
        wa_log_level: WaLogLevel::Off,
        debug_dump: false,
        phone_number: "123456789".to_string(),
        superuser: vec!["123456789".to_string()],
    })
}

/// Helper to construct synthetic MessageInfo and Message pairs for persistence testing.
fn synthetic_message(id: &str, text: &str) -> (MessageInfo, Message) {
    let info = MessageInfo {
        id: id.to_string(),
        timestamp: chrono::Utc::now(),
        push_name: "ConcurrencyBenchUser".to_string(),
        source: whatsapp_rust::wacore::types::message::MessageSource {
            chat: "123456789@s.whatsapp.net".parse().unwrap(),
            sender: "987654321@s.whatsapp.net".parse().unwrap(),
            is_from_me: false,
            is_group: false,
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

/// 1. Benchmark concurrent reads on AppState mode, warmup, and autoread enums across 16 threads.
///
/// This measures RwLock reader contention prior to Milestone 6 lock-free AtomicU8 migration.
fn bench_state_enum_reads(c: &mut Criterion) {
    let rt = Runtime::new().unwrap();
    let state = {
        let _guard = rt.enter();
        AppState::load(create_benchmark_config())
    };

    let num_threads = 16;
    let iters_per_thread = 500;
    let pool = BarrierPool::new(num_threads, |_worker_id, start, done, stop| {
        let st = Arc::clone(&state);
        std::thread::spawn(move || {
            loop {
                start.wait();
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                for _ in 0..iters_per_thread {
                    black_box(st.get_mode());
                    black_box(st.get_warmup());
                    black_box(st.get_autoread());
                }
                done.wait();
            }
        })
    });

    let mut group = c.benchmark_group("concurrency_state_enum_reads");
    group.measurement_time(Duration::from_secs(5));
    group.throughput(Throughput::Elements(
        (num_threads * iters_per_thread * 3) as u64,
    ));

    group.bench_function("bench_state_enum_reads_16_threads", |b| {
        b.iter(|| pool.trigger_and_wait());
    });
    group.finish();
}

/// 2. Benchmark get_expiration under 16 concurrent threads.
///
/// Tests both single-JID hot spot (DashMap shard lock contention) and distinct JIDs.
fn bench_expiration_contention(c: &mut Criterion) {
    let rt = Runtime::new().unwrap();
    let state = {
        let _guard = rt.enter();
        AppState::load(create_benchmark_config())
    };

    let hot_jid = "hot_group@g.us".to_string();
    state.set_expiration(hot_jid.clone(), 86400);

    for i in 0..16 {
        state.set_expiration(format!("distinct_{}@s.whatsapp.net", i), 86400);
    }

    let num_threads = 16;
    let iters_per_thread = 500;

    let pool_single = BarrierPool::new(num_threads, |_worker_id, start, done, stop| {
        let st = Arc::clone(&state);
        let jid = hot_jid.clone();
        std::thread::spawn(move || {
            loop {
                start.wait();
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                for _ in 0..iters_per_thread {
                    black_box(st.get_expiration(&jid));
                }
                done.wait();
            }
        })
    });

    let pool_distinct = BarrierPool::new(num_threads, |worker_id, start, done, stop| {
        let st = Arc::clone(&state);
        let jid = format!("distinct_{}@s.whatsapp.net", worker_id);
        std::thread::spawn(move || {
            loop {
                start.wait();
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                for _ in 0..iters_per_thread {
                    black_box(st.get_expiration(&jid));
                }
                done.wait();
            }
        })
    });

    let mut group = c.benchmark_group("concurrency_expiration");
    group.measurement_time(Duration::from_secs(5));
    group.throughput(Throughput::Elements(
        (num_threads * iters_per_thread) as u64,
    ));

    group.bench_function("bench_expiration_contention_single_jid", |b| {
        b.iter(|| pool_single.trigger_and_wait());
    });

    group.bench_function("bench_expiration_contention_distinct_jids", |b| {
        b.iter(|| pool_distinct.trigger_and_wait());
    });
    group.finish();
}

/// 3. Benchmark concurrent message persistence throughput across 16 Tokio async tasks.
///
/// Measures JsonlStore LRU recent_order lock contention and write_tx channel throughput.
fn bench_store_save_concurrency(c: &mut Criterion) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(16)
        .enable_all()
        .build()
        .unwrap();

    let _guard = rt.enter();
    let temp_dir = TempDirGuard::new("store_concurrency");
    let store_file = temp_dir.path().join("messages.jsonl");
    let store = JsonlStore::new(&store_file);

    let num_tasks = 16;
    let msgs_per_task = 10;
    let mut precomputed_batches = Vec::with_capacity(num_tasks);
    for task_id in 0..num_tasks {
        let mut batch = Vec::with_capacity(msgs_per_task);
        for msg_id in 0..msgs_per_task {
            let id_str = format!("MSG_CONC_{}_{}", task_id, msg_id);
            batch.push(synthetic_message(
                &id_str,
                "Concurrent message persistence throughput payload test",
            ));
        }
        precomputed_batches.push(batch);
    }
    let precomputed = Arc::new(precomputed_batches);

    let mut group = c.benchmark_group("concurrency_store_save");
    group.measurement_time(Duration::from_secs(6));
    group.throughput(Throughput::Elements((num_tasks * msgs_per_task) as u64));

    group.bench_function("bench_store_save_concurrency_16_tasks", |b| {
        b.to_async(&rt).iter(|| {
            let store_ref = Arc::clone(&store);
            let batches = Arc::clone(&precomputed);
            async move {
                let mut join_handles = Vec::with_capacity(num_tasks);
                for task_idx in 0..num_tasks {
                    let s = Arc::clone(&store_ref);
                    let batch = batches[task_idx].clone();
                    join_handles.push(tokio::spawn(async move {
                        for (info, msg) in &batch {
                            let _ = s.save(info, msg).await;
                        }
                    }));
                }
                for handle in join_handles {
                    let _ = handle.await;
                }
            }
        });
    });
    group.finish();
}

/// 4. Benchmark command map lookup against COMMAND_MAP.
///
/// Tests single-threaded hits/aliases/misses and 16-thread concurrent lookups.
fn bench_command_map_lookup(c: &mut Criterion) {
    let mut group = c.benchmark_group("concurrency_command_map");
    group.measurement_time(Duration::from_secs(4));

    let primary_keys = ["ping", "menu", "info", "set", "rvo", "gc", "block"];
    let alias_keys = ["p", "open", "view"];
    let miss_keys = ["nonexistent", "help_me", "random_string", "foo_bar"];

    group.bench_function("lookup_hit_primary", |b| {
        let mut idx = 0;
        b.iter(|| {
            let key = primary_keys[idx % primary_keys.len()];
            idx += 1;
            black_box(COMMAND_MAP.get(key));
        });
    });

    group.bench_function("lookup_hit_alias", |b| {
        let mut idx = 0;
        b.iter(|| {
            let key = alias_keys[idx % alias_keys.len()];
            idx += 1;
            black_box(COMMAND_MAP.get(key));
        });
    });

    group.bench_function("lookup_miss", |b| {
        let mut idx = 0;
        b.iter(|| {
            let key = miss_keys[idx % miss_keys.len()];
            idx += 1;
            black_box(COMMAND_MAP.get(key));
        });
    });

    let num_threads = 16;
    let iters_per_thread = 1000;
    let mixed_keys = [
        "ping",
        "menu",
        "nonexistent",
        "info",
        "p",
        "set",
        "unknown_cmd",
        "rvo",
    ];

    let pool = BarrierPool::new(num_threads, |_worker_id, start, done, stop| {
        std::thread::spawn(move || {
            let mut local_idx = 0;
            loop {
                start.wait();
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                for _ in 0..iters_per_thread {
                    let k = mixed_keys[local_idx % mixed_keys.len()];
                    local_idx += 1;
                    black_box(COMMAND_MAP.get(k));
                }
                done.wait();
            }
        })
    });

    group.throughput(Throughput::Elements(
        (num_threads * iters_per_thread) as u64,
    ));
    group.bench_function("lookup_concurrent_16_threads", |b| {
        b.iter(|| pool.trigger_and_wait());
    });

    group.finish();
}

criterion_group!(
    benches,
    bench_state_enum_reads,
    bench_expiration_contention,
    bench_store_save_concurrency,
    bench_command_map_lookup,
);
criterion_main!(benches);
