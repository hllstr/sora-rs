// benches/bench_tuning.rs
// Criterion tuning benchmark suite for sora-rs.
// Evaluates compiler optimization profiles, LTO, and end-to-end synthetic message pipeline throughput.
// STRICT: Zero emojis, English only, synthetic in-memory data, zero network calls.

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use sora_on_rust::config::{
    AppConfig, AutoreadMode, BotMode, PairingMethod, WaLogLevel, WarmupMode,
};
use sora_on_rust::handler::event_handler;
use sora_on_rust::state::AppState;
use std::sync::Arc;
use std::time::Duration;
use whatsapp_rust::bot::Bot;
use whatsapp_rust::client::Client;
use whatsapp_rust::store::SqliteStore;
use whatsapp_rust::wacore::types::events::{BatchOrigin, Event, InboundMessage, MessageBatch};
use whatsapp_rust::wacore::types::message::MessageInfo;
use whatsapp_rust::waproto::whatsapp::Message;

/// Helper to generate a benchmark AppConfig with in-memory settings and zero network dependencies.
fn create_tuning_config() -> Arc<AppConfig> {
    Arc::new(AppConfig {
        prefixes: vec!["!".to_string(), ".".to_string(), "/".to_string()],
        session_path: "temp/bench_tune_session.db".to_string(),
        custom_code: "1234".to_string(),
        mode: BotMode::SelfMode,
        warmup: WarmupMode::Off,
        autoread: AutoreadMode::Off,
        pairing: PairingMethod::Qr,
        show_online: false,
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

/// Helper to construct synthetic InboundMessage with given text and sender ID.
fn build_synthetic_inbound(msg_id: &str, sender_id: &str, text: &str) -> InboundMessage {
    let info = MessageInfo {
        id: msg_id.to_string(),
        timestamp: chrono::Utc::now(),
        push_name: "TuningBenchUser".to_string(),
        source: whatsapp_rust::wacore::types::message::MessageSource {
            chat: "123456789@s.whatsapp.net".parse().unwrap(),
            sender: format!("{}@s.whatsapp.net", sender_id).parse().unwrap(),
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

    InboundMessage::builder()
        .message(Arc::new(msg))
        .info(Arc::new(info))
        .build()
}

/// Helper to construct a synthetic Event::Messages MessageBatch.
fn build_message_batch_event(inbound_messages: Vec<InboundMessage>) -> Arc<Event> {
    let batch = MessageBatch::builder()
        .messages(Arc::from(inbound_messages))
        .origin(BatchOrigin::Live)
        .build();
    Arc::new(Event::Messages(batch))
}

/// Helper to initialize an in-memory client and bot state without any external network services.
async fn setup_pipeline_environment() -> (Arc<Client>, Arc<AppConfig>, Arc<AppState>) {
    let config = create_tuning_config();
    let state = AppState::load(config.clone());

    let backend = SqliteStore::new("file:memdb_tune?mode=memory&cache=shared")
        .await
        .expect("Failed to initialize in-memory SQLite store for tuning benchmark");

    let bot = Bot::builder()
        .with_backend(backend)
        .build()
        .await
        .expect("Failed to build in-memory bot client for tuning benchmark");

    let client = bot.client();
    (client, config, state)
}

/// Benchmark end-to-end synthetic message pipeline processing through handler and state checks.
/// Exercises protobuf text extraction, timestamp verification, prefix lookup, command tokenization,
/// COMMAND_MAP hash lookup, and bot mode access control.
fn bench_synthetic_message_pipeline(c: &mut Criterion) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap();

    let (client, config, state) = rt.block_on(setup_pipeline_environment());

    // Pre-build synthetic message batches outside the timing loop.
    let batch_10_mixed = {
        let mut msgs = Vec::with_capacity(10);
        for i in 0..10 {
            let (sender, text) = if i % 2 == 0 {
                ("non_privileged_user", "!ping")
            } else {
                ("regular_chat_user", "Hello this is a regular chat message")
            };
            msgs.push(build_synthetic_inbound(
                &format!("MSG_MIX_10_{}", i),
                sender,
                text,
            ));
        }
        build_message_batch_event(msgs)
    };

    let batch_50_mixed = {
        let mut msgs = Vec::with_capacity(50);
        for i in 0..50 {
            let (sender, text) = match i % 4 {
                0 => ("unprivileged_sender_1", "!ping"),
                1 => ("unprivileged_sender_2", ".menu full"),
                2 => ("unprivileged_sender_3", "!info bot"),
                _ => (
                    "chat_user_regular",
                    "Synthetic pipeline conversational message batch test",
                ),
            };
            msgs.push(build_synthetic_inbound(
                &format!("MSG_MIX_50_{}", i),
                sender,
                text,
            ));
        }
        build_message_batch_event(msgs)
    };

    let batch_10_commands = {
        let mut msgs = Vec::with_capacity(10);
        for i in 0..10 {
            msgs.push(build_synthetic_inbound(
                &format!("MSG_CMD_10_{}", i),
                "unprivileged_sender",
                "!ping",
            ));
        }
        build_message_batch_event(msgs)
    };

    let batch_10_conversational = {
        let mut msgs = Vec::with_capacity(10);
        for i in 0..10 {
            msgs.push(build_synthetic_inbound(
                &format!("MSG_CONV_10_{}", i),
                "chat_user",
                "Non-command conversational message flowing through handler and state checks",
            ));
        }
        build_message_batch_event(msgs)
    };

    let mut group = c.benchmark_group("tuning_synthetic_message_pipeline");
    group.measurement_time(Duration::from_secs(5));

    group.throughput(Throughput::Elements(10));
    group.bench_function("pipeline_batch_10_mixed", |b| {
        let event = Arc::clone(&batch_10_mixed);
        let cl = Arc::clone(&client);
        let cfg = Arc::clone(&config);
        let st = Arc::clone(&state);
        b.to_async(&rt).iter(|| {
            let e = Arc::clone(&event);
            let c = Arc::clone(&cl);
            let cf = Arc::clone(&cfg);
            let s = Arc::clone(&st);
            async move {
                event_handler(e, c, cf, s).await;
            }
        });
    });

    group.throughput(Throughput::Elements(50));
    group.bench_function("pipeline_batch_50_mixed", |b| {
        let event = Arc::clone(&batch_50_mixed);
        let cl = Arc::clone(&client);
        let cfg = Arc::clone(&config);
        let st = Arc::clone(&state);
        b.to_async(&rt).iter(|| {
            let e = Arc::clone(&event);
            let c = Arc::clone(&cl);
            let cf = Arc::clone(&cfg);
            let s = Arc::clone(&st);
            async move {
                event_handler(e, c, cf, s).await;
            }
        });
    });

    group.throughput(Throughput::Elements(10));
    group.bench_function("pipeline_batch_10_commands_only", |b| {
        let event = Arc::clone(&batch_10_commands);
        let cl = Arc::clone(&client);
        let cfg = Arc::clone(&config);
        let st = Arc::clone(&state);
        b.to_async(&rt).iter(|| {
            let e = Arc::clone(&event);
            let c = Arc::clone(&cl);
            let cf = Arc::clone(&cfg);
            let s = Arc::clone(&st);
            async move {
                event_handler(e, c, cf, s).await;
            }
        });
    });

    group.throughput(Throughput::Elements(10));
    group.bench_function("pipeline_batch_10_conversational_only", |b| {
        let event = Arc::clone(&batch_10_conversational);
        let cl = Arc::clone(&client);
        let cfg = Arc::clone(&config);
        let st = Arc::clone(&state);
        b.to_async(&rt).iter(|| {
            let e = Arc::clone(&event);
            let c = Arc::clone(&cl);
            let cf = Arc::clone(&cfg);
            let s = Arc::clone(&st);
            async move {
                event_handler(e, c, cf, s).await;
            }
        });
    });

    group.finish();
}

criterion_group!(benches, bench_synthetic_message_pipeline,);
criterion_main!(benches);
