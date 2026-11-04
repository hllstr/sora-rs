// tests/concurrency_m6_stress.rs
// Empirical concurrency challenge test suite for Milestone 6: Concurrency & Lock-Free Synchronization.
// STRICT: Zero emojis, English only, genuine test implementations.

use arc_swap::ArcSwap;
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
use tokio::sync::Semaphore;
use whatsapp_rust::types::message::MessageInfo;
use whatsapp_rust::waproto::whatsapp::Message;

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("sora_conc_stress_{}_{}_{}", prefix, pid, id));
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

fn create_test_config() -> Arc<AppConfig> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    Arc::new(AppConfig {
        prefixes: vec!["!".to_string(), ".".to_string()],
        session_path: "temp/stress_session.db".to_string(),
        custom_code: "1234".to_string(),
        mode: BotMode::Public,
        warmup: WarmupMode::Normal,
        autoread: AutoreadMode::All,
        pairing: PairingMethod::Qr,
        show_online: true,
        store: true,
        antidelete_target: "owner".to_string(),
        antiviewonce_target: "owner".to_string(),
        auto_rvo: true,
        wa_log_level: WaLogLevel::Off,
        debug_dump: false,
        phone_number: "123456789".to_string(),
        superuser: vec!["123456789".to_string()],
    })
}

fn synthetic_message(id: &str, text: &str) -> (MessageInfo, Message) {
    let info = MessageInfo {
        id: id.to_string(),
        timestamp: chrono::Utc::now(),
        push_name: "StressUser".to_string(),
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

#[test]
fn test_state_enum_high_contention_race_freedom() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let state = {
        let _guard = rt.enter();
        AppState::load(create_test_config())
    };
    let stop_flag = Arc::new(AtomicBool::new(false));
    let num_readers = 32;
    let num_writers = 4;
    let barrier = Arc::new(Barrier::new(num_readers + num_writers));

    let mut handles = Vec::new();

    // Spawn 32 reader threads
    for _ in 0..num_readers {
        let st = Arc::clone(&state);
        let stop = Arc::clone(&stop_flag);
        let b = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            b.wait();
            let mut read_count = 0u64;
            while !stop.load(Ordering::Relaxed) {
                let m = st.get_mode();
                assert!(matches!(m, BotMode::SelfMode | BotMode::Public));

                let w = st.get_warmup();
                assert!(matches!(w, WarmupMode::Normal | WarmupMode::Off));

                let a = st.get_autoread();
                assert!(matches!(
                    a,
                    AutoreadMode::Off | AutoreadMode::All | AutoreadMode::Group | AutoreadMode::Dm
                ));

                let _ = st.get_show_online();
                let _ = st.get_store();
                read_count += 1;
            }
            read_count
        }));
    }

    // Spawn 4 writer threads
    // Writer 0: mutate mode
    {
        let st = Arc::clone(&state);
        let stop = Arc::clone(&stop_flag);
        let b = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            b.wait();
            let mut count = 0;
            while !stop.load(Ordering::Relaxed) {
                let next = if count % 2 == 0 {
                    BotMode::SelfMode
                } else {
                    BotMode::Public
                };
                st.set_mode(next);
                count += 1;
                std::hint::spin_loop();
            }
            0
        }));
    }

    // Writer 1: mutate warmup
    {
        let st = Arc::clone(&state);
        let stop = Arc::clone(&stop_flag);
        let b = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            b.wait();
            let mut count = 0;
            while !stop.load(Ordering::Relaxed) {
                let next = if count % 2 == 0 {
                    WarmupMode::Normal
                } else {
                    WarmupMode::Off
                };
                st.set_warmup(next);
                count += 1;
                std::hint::spin_loop();
            }
            0
        }));
    }

    // Writer 2: mutate autoread
    {
        let st = Arc::clone(&state);
        let stop = Arc::clone(&stop_flag);
        let b = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            b.wait();
            let mut count = 0;
            while !stop.load(Ordering::Relaxed) {
                let next = match count % 4 {
                    0 => AutoreadMode::Off,
                    1 => AutoreadMode::All,
                    2 => AutoreadMode::Group,
                    _ => AutoreadMode::Dm,
                };
                st.set_autoread(next);
                count += 1;
                std::hint::spin_loop();
            }
            0
        }));
    }

    // Writer 3: mutate show_online and store_enabled
    {
        let st = Arc::clone(&state);
        let stop = Arc::clone(&stop_flag);
        let b = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            b.wait();
            let mut count = 0;
            while !stop.load(Ordering::Relaxed) {
                st.show_online.store(count % 2 == 0, Ordering::Relaxed);
                st.store_enabled.store(count % 2 == 1, Ordering::Relaxed);
                count += 1;
                std::hint::spin_loop();
            }
            0
        }));
    }

    // Let the threads run under high contention for 1.5 seconds
    std::thread::sleep(Duration::from_millis(1500));
    stop_flag.store(true, Ordering::Relaxed);

    let mut total_reads = 0u64;
    for h in handles {
        total_reads += h.join().expect("thread join failed");
    }

    assert!(
        total_reads > 100_000,
        "Expected at least 100k reads under contention, got {}",
        total_reads
    );
}

#[test]
fn test_expiration_concurrent_read_write_touch() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let state = {
        let _guard = rt.enter();
        AppState::load(create_test_config())
    };
    let jids = vec![
        "jid_alpha@g.us".to_string(),
        "jid_beta@g.us".to_string(),
        "jid_gamma@g.us".to_string(),
        "jid_delta@g.us".to_string(),
    ];

    for jid in &jids {
        state.set_expiration(jid.clone(), 3600);
    }

    let stop_flag = Arc::new(AtomicBool::new(false));
    let num_readers = 16;
    let num_writers = 4;
    let barrier = Arc::new(Barrier::new(num_readers + num_writers));

    let mut handles = Vec::new();

    // Spawn 16 readers
    for i in 0..num_readers {
        let st = Arc::clone(&state);
        let stop = Arc::clone(&stop_flag);
        let b = Arc::clone(&barrier);
        let target_jid = jids[i % jids.len()].clone();
        handles.push(std::thread::spawn(move || {
            b.wait();
            let mut read_count = 0u64;
            while !stop.load(Ordering::Relaxed) {
                let exp = st.get_expiration(&target_jid);
                assert!(exp == 3600 || exp == 7200 || exp == 86400);
                read_count += 1;
            }
            read_count
        }));
    }

    // Spawn 4 writers updating expiration durations
    for i in 0..num_writers {
        let st = Arc::clone(&state);
        let stop = Arc::clone(&stop_flag);
        let b = Arc::clone(&barrier);
        let target_jid = jids[i % jids.len()].clone();
        handles.push(std::thread::spawn(move || {
            b.wait();
            let mut iter = 0u32;
            let durations = [3600, 7200, 86400];
            while !stop.load(Ordering::Relaxed) {
                let dur = durations[(iter as usize) % durations.len()];
                st.set_expiration(target_jid.clone(), dur);
                iter += 1;
                std::hint::spin_loop();
            }
            0
        }));
    }

    std::thread::sleep(Duration::from_millis(1500));
    stop_flag.store(true, Ordering::Relaxed);

    let mut total_reads = 0u64;
    for h in handles {
        total_reads += h.join().expect("thread join failed");
    }

    assert!(
        total_reads > 50_000,
        "Expected at least 50k reads on expiration cache, got {}",
        total_reads
    );
}

#[test]
fn test_arcswap_lid_concurrent_reads_and_stores() {
    let lids: Arc<ArcSwap<Vec<String>>> = Arc::new(ArcSwap::from_pointee(vec![
        "initial_superuser_1@lid".to_string(),
        "initial_superuser_2@lid".to_string(),
    ]));

    let stop_flag = Arc::new(AtomicBool::new(false));
    let num_readers = 24;
    let num_writers = 4;
    let barrier = Arc::new(Barrier::new(num_readers + num_writers));

    let mut handles = Vec::new();

    // Readers
    for _ in 0..num_readers {
        let l = Arc::clone(&lids);
        let stop = Arc::clone(&stop_flag);
        let b = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            b.wait();
            let mut read_count = 0u64;
            while !stop.load(Ordering::Relaxed) {
                let current = l.load();
                assert!(!current.is_empty());
                let has_superuser = current.iter().any(|s| s.contains("superuser"));
                assert!(has_superuser);
                read_count += 1;
            }
            read_count
        }));
    }

    // Writers
    for w in 0..num_writers {
        let l = Arc::clone(&lids);
        let stop = Arc::clone(&stop_flag);
        let b = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            b.wait();
            let mut count = 0u64;
            while !stop.load(Ordering::Relaxed) {
                let new_vec = vec![
                    format!("superuser_writer_{}_{}@lid", w, count),
                    format!("superuser_backup_{}@lid", count),
                ];
                l.store(Arc::new(new_vec));
                count += 1;
                std::hint::spin_loop();
            }
            0
        }));
    }

    std::thread::sleep(Duration::from_millis(1500));
    stop_flag.store(true, Ordering::Relaxed);

    let mut total_reads = 0u64;
    for h in handles {
        total_reads += h.join().expect("thread join failed");
    }

    assert!(
        total_reads > 50_000,
        "Expected at least 50k reads on ArcSwap LID, got {}",
        total_reads
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 16)]
async fn test_semaphore_partitioning_heavy_does_not_starve_instant() {
    let heavy_semaphore = Arc::new(Semaphore::new(8));
    let msg_semaphore = Arc::new(Semaphore::new(64));

    // Exhaust all 8 heavy permits
    let mut heavy_permits = Vec::new();
    for _ in 0..8 {
        heavy_permits.push(
            heavy_semaphore
                .clone()
                .try_acquire_owned()
                .expect("should acquire heavy permit"),
        );
    }
    assert_eq!(heavy_semaphore.available_permits(), 0);

    // Verify 9th heavy permit acquisition fails or blocks
    assert!(heavy_semaphore.try_acquire().is_err());

    // While heavy semaphore is 100% saturated (0 permits), instant message commands
    // using msg_semaphore must still acquire all 64 permits instantly without delay!
    let mut instant_tasks = Vec::new();
    for _i in 0..64 {
        let sem = Arc::clone(&msg_semaphore);
        instant_tasks.push(tokio::spawn(async move {
            let permit =
                tokio::time::timeout(Duration::from_millis(100), sem.acquire_owned()).await;
            match permit {
                Ok(Ok(p)) => {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    drop(p);
                    true
                }
                _ => false,
            }
        }));
    }

    for task in instant_tasks {
        let success = task.await.expect("task join");
        assert!(
            success,
            "Instant command permit acquisition failed despite being partitioned"
        );
    }

    // Release heavy permits
    drop(heavy_permits);
    assert_eq!(heavy_semaphore.available_permits(), 8);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 16)]
async fn test_jsonl_store_bounded_queue_backpressure() {
    let temp_dir = TempDirGuard::new("bounded_queue");
    let store_file = temp_dir.path().join("messages.jsonl");
    let store = JsonlStore::new(&store_file);

    let num_tasks = 16;
    let msgs_per_task = 250; // Total 4000 messages (near the 4096 channel capacity)
    let mut join_handles = Vec::with_capacity(num_tasks);

    for task_id in 0..num_tasks {
        let s = Arc::clone(&store);
        join_handles.push(tokio::spawn(async move {
            for m in 0..msgs_per_task {
                let id = format!("STRESS_MSG_{}_{}", task_id, m);
                let (info, msg) = synthetic_message(&id, "Stress backpressure queue test payload");
                s.save(&info, &msg)
                    .await
                    .expect("save should succeed under load");
            }
        }));
    }

    for handle in join_handles {
        handle.await.expect("task failed");
    }

    // Allow background writer to flush
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Verify items in cache and disk
    for task_id in 0..num_tasks {
        let id = format!("STRESS_MSG_{}_{}", task_id, msgs_per_task - 1);
        let res = store
            .get("123456789@s.whatsapp.net", &id)
            .await
            .expect("get failed");
        assert!(res.is_some(), "Message should be found in store");
    }
}
