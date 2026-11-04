// benches/bench_memory.rs
// Criterion benchmark suite for memory allocations and CPU efficiency in sora-rs.
// STRICT: Zero emojis, English only, synthetic in-memory data, zero network calls.

use criterion::{Criterion, black_box, criterion_group, criterion_main};
use sora_on_rust::config::{
    AppConfig, AutoreadMode, BotMode, PairingMethod, WaLogLevel, WarmupMode,
};
use sora_on_rust::state::AppState;
use sora_on_rust::store::types::StoredMessage;
use std::sync::Arc;
use tokio::runtime::Runtime;
use whatsapp_rust::Jid;
use whatsapp_rust::types::message::MessageInfo;
use whatsapp_rust::waproto::whatsapp::Message;

/// Benchmark 1: bench_stored_message_from_inbound
/// Measures heap allocations and Protobuf serialization overhead in StoredMessage::from_inbound.
pub fn bench_stored_message_from_inbound(c: &mut Criterion) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut group = c.benchmark_group("bench_stored_message_from_inbound");

    // Case A: Plain conversation message
    let info_text = MessageInfo {
        id: "MSG_TEXT_001".to_string(),
        timestamp: chrono::Utc::now(),
        push_name: "TextUser".to_string(),
        source: whatsapp_rust::wacore::types::message::MessageSource {
            chat: "123456789@s.whatsapp.net".parse().unwrap(),
            sender: "123456789@s.whatsapp.net".parse().unwrap(),
            ..Default::default()
        },
        ..Default::default()
    };
    let msg_text = Message {
        conversation: Some("Standard text message payload for benchmark".to_string()),
        ..Default::default()
    };

    group.bench_function("plain_text_message", |b| {
        b.iter(|| {
            let stored = StoredMessage::from_inbound(black_box(&info_text), black_box(&msg_text));
            black_box(stored);
        });
    });

    // Case B: Extended text message with quoted context and mentions
    let info_ctx = MessageInfo {
        id: "MSG_CTX_001".to_string(),
        timestamp: chrono::Utc::now(),
        push_name: "ContextUser".to_string(),
        source: whatsapp_rust::wacore::types::message::MessageSource {
            chat: "987654321@s.whatsapp.net".parse().unwrap(),
            sender: "987654321@s.whatsapp.net".parse().unwrap(),
            ..Default::default()
        },
        ..Default::default()
    };
    let context_info = whatsapp_rust::waproto::whatsapp::ContextInfo {
        stanza_id: Some("STANZA_REF_001".to_string()),
        participant: Some("111222333@s.whatsapp.net".to_string()),
        quoted_message: whatsapp_rust::buffa::MessageField::some(Message {
            conversation: Some("Quoted text content from earlier exchange".to_string()),
            ..Default::default()
        }),
        mentioned_jid: vec!["111222333@s.whatsapp.net".to_string()],
        expiration: Some(86400),
        ..Default::default()
    };

    let msg_ctx = Message {
        extended_text_message: whatsapp_rust::buffa::MessageField::some(
            whatsapp_rust::waproto::whatsapp::message::ExtendedTextMessage {
                text: Some("Extended text referencing a quoted message".to_string()),
                context_info: whatsapp_rust::buffa::MessageField::some(context_info),
                ..Default::default()
            },
        ),
        ..Default::default()
    };

    group.bench_function("extended_text_with_context", |b| {
        b.iter(|| {
            let stored = StoredMessage::from_inbound(black_box(&info_ctx), black_box(&msg_ctx));
            black_box(stored);
        });
    });

    // Case C: Image media message with caption and cryptographic hashes
    let info_media = MessageInfo {
        id: "MSG_MEDIA_001".to_string(),
        timestamp: chrono::Utc::now(),
        push_name: "MediaUser".to_string(),
        source: whatsapp_rust::wacore::types::message::MessageSource {
            chat: "555666777@s.whatsapp.net".parse().unwrap(),
            sender: "555666777@s.whatsapp.net".parse().unwrap(),
            ..Default::default()
        },
        ..Default::default()
    };
    let msg_media = Message {
        image_message: whatsapp_rust::buffa::MessageField::some(
            whatsapp_rust::waproto::whatsapp::message::ImageMessage {
                url: Some("https://example.com/media/file001.jpg".to_string()),
                mimetype: Some("image/jpeg".to_string()),
                caption: Some("Synthetic media caption text description".to_string()),
                file_sha256: Some(vec![10u8; 32]),
                file_enc_sha256: Some(vec![20u8; 32]),
                media_key: Some(vec![30u8; 32]),
                file_length: Some(204800),
                ..Default::default()
            },
        ),
        ..Default::default()
    };

    group.bench_function("image_media_message", |b| {
        b.iter(|| {
            let stored = StoredMessage::from_inbound(black_box(&info_media), black_box(&msg_media));
            black_box(stored);
        });
    });

    group.finish();
}

/// Baseline command tokenization extracted directly from src/handler.rs lines 166-194.
fn tokenize_baseline(prefixes: &[String], text: &str) -> Option<(String, Vec<String>, String)> {
    let found_prefix = prefixes.iter().find(|p| text.starts_with(p.as_str()));
    let prefix_len = found_prefix?.len();

    let base = &text[prefix_len..];
    let mut parts = base.split_whitespace();
    let cmd_name = parts.next().unwrap_or("").to_lowercase();
    let args: Vec<&str> = parts.collect();
    let body = base
        .strip_prefix(&cmd_name)
        .unwrap_or("")
        .trim()
        .to_string();
    let args_owned: Vec<String> = args.into_iter().map(str::to_owned).collect();

    Some((cmd_name, args_owned, body))
}

/// Zero-allocation borrowed slice command tokenization (Milestone 4 target).
fn tokenize_borrowed<'a>(prefixes: &[String], text: &'a str) -> Option<(&'a str, &'a str)> {
    let found_prefix = prefixes.iter().find(|p| text.starts_with(p.as_str()));
    let prefix_len = found_prefix?.len();

    let base = &text[prefix_len..];
    let trimmed = base.trim_start();
    let mut split = trimmed.split_terminator(|c: char| c.is_whitespace());
    let cmd_name = split.next().unwrap_or("");
    let remainder = trimmed[cmd_name.len()..].trim_start();

    Some((cmd_name, remainder))
}

/// Benchmark 2: bench_command_tokenization
/// Measures string slicing, lowercasing, and vector heap allocations during command parsing.
pub fn bench_command_tokenization(c: &mut Criterion) {
    let prefixes = vec![".".to_string(), "!".to_string(), "/".to_string()];

    let mut group = c.benchmark_group("bench_command_tokenization");

    let simple_cmd = ".ping";
    let cmd_with_args = ".set mode public";
    let long_cmd =
        ".rvo --target 123456789@s.whatsapp.net --force extra arguments here for benchmarking";
    let non_cmd = "hello world this is a normal conversational message without any command prefix";

    group.bench_function("simple_command", |b| {
        b.iter(|| {
            let res = tokenize_baseline(black_box(&prefixes), black_box(simple_cmd));
            black_box(res);
        });
    });

    group.bench_function("command_with_args", |b| {
        b.iter(|| {
            let res = tokenize_baseline(black_box(&prefixes), black_box(cmd_with_args));
            black_box(res);
        });
    });

    group.bench_function("long_command_multiple_args", |b| {
        b.iter(|| {
            let res = tokenize_baseline(black_box(&prefixes), black_box(long_cmd));
            black_box(res);
        });
    });

    group.bench_function("non_command_rejection", |b| {
        b.iter(|| {
            let res = tokenize_baseline(black_box(&prefixes), black_box(non_cmd));
            black_box(res);
        });
    });

    // Zero-allocation borrowed tokenization target comparison
    group.bench_function("borrowed_zero_alloc_target", |b| {
        b.iter(|| {
            let res = tokenize_borrowed(black_box(&prefixes), black_box(cmd_with_args));
            black_box(res);
        });
    });

    group.finish();
}

/// Benchmark 3: bench_send_macro_expiration
/// Measures DashMap shard contention and the redundant heap allocation from $dst.to_string().
pub fn bench_send_macro_expiration(c: &mut Criterion) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let rt = Runtime::new().unwrap();
    let _guard = rt.enter();

    let config = Arc::new(AppConfig {
        prefixes: vec![".".to_string()],
        session_path: "database/session".to_string(),
        custom_code: "sora".to_string(),
        mode: BotMode::Public,
        warmup: WarmupMode::Normal,
        autoread: AutoreadMode::Off,
        pairing: PairingMethod::Code,
        show_online: true,
        store: false,
        antidelete_target: "owner".to_string(),
        antiviewonce_target: "owner".to_string(),
        auto_rvo: true,
        wa_log_level: WaLogLevel::Off,
        debug_dump: false,
        phone_number: "123456789".to_string(),
        superuser: vec!["123456789".to_string()],
    });

    let state = AppState::load(config);

    let jid_hit_str = "123456789@s.whatsapp.net";
    let jid_miss_str = "999888777@s.whatsapp.net";
    state.set_expiration(jid_hit_str.to_string(), 86400);

    let jid_hit: Jid = jid_hit_str.parse().unwrap();
    let jid_miss: Jid = jid_miss_str.parse().unwrap();

    let mut group = c.benchmark_group("bench_send_macro_expiration");

    // Case 1: Baseline send macro behavior (allocating String via $dst.to_string() on cache hit)
    group.bench_function("macro_allocating_lookup_hit", |b| {
        b.iter(|| {
            let exp = state.get_expiration(&black_box(&jid_hit).to_string());
            black_box(exp);
        });
    });

    // Case 2: Baseline send macro behavior (allocating String via $dst.to_string() on cache miss)
    group.bench_function("macro_allocating_lookup_miss", |b| {
        b.iter(|| {
            let exp = state.get_expiration(&black_box(&jid_miss).to_string());
            black_box(exp);
        });
    });

    // Case 3: Zero-allocation borrowed slice lookup on hit (target optimization)
    group.bench_function("borrowed_slice_lookup_hit", |b| {
        b.iter(|| {
            let exp = state.get_expiration(black_box(jid_hit_str));
            black_box(exp);
        });
    });

    // Case 4: Zero-allocation borrowed slice lookup on miss (target optimization)
    group.bench_function("borrowed_slice_lookup_miss", |b| {
        b.iter(|| {
            let exp = state.get_expiration(black_box(jid_miss_str));
            black_box(exp);
        });
    });

    group.finish();
}

/// Benchmark 4: bench_auto_rvo_context_detection
/// Measures zero-allocation view_once detection across inbound ContextInfo stubs.
pub fn bench_auto_rvo_context_detection(c: &mut Criterion) {
    use whatsapp_rust::buffa::MessageField;
    use whatsapp_rust::waproto::whatsapp as wa;

    let vo_image = wa::ContextInfo {
        quoted_message: MessageField::some(wa::Message {
            image_message: MessageField::some(wa::message::ImageMessage {
                view_once: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    };

    let vo_video = wa::ContextInfo {
        quoted_message: MessageField::some(wa::Message {
            video_message: MessageField::some(wa::message::VideoMessage {
                view_once: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    };

    let regular_text = wa::ContextInfo {
        quoted_message: MessageField::some(wa::Message {
            conversation: Some("Hello there".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };

    let empty_context = wa::ContextInfo::default();

    let mut group = c.benchmark_group("bench_auto_rvo_context_detection");

    group.bench_function("detect_view_once_image", |b| {
        b.iter(|| {
            let res = sora_on_rust::handler::is_context_view_once(black_box(&vo_image));
            black_box(res);
        });
    });

    group.bench_function("detect_view_once_video", |b| {
        b.iter(|| {
            let res = sora_on_rust::handler::is_context_view_once(black_box(&vo_video));
            black_box(res);
        });
    });

    group.bench_function("detect_regular_message_miss", |b| {
        b.iter(|| {
            let res = sora_on_rust::handler::is_context_view_once(black_box(&regular_text));
            black_box(res);
        });
    });

    group.bench_function("detect_empty_context_miss", |b| {
        b.iter(|| {
            let res = sora_on_rust::handler::is_context_view_once(black_box(&empty_context));
            black_box(res);
        });
    });

    group.finish();
}

criterion_group!(
    benches,
    bench_stored_message_from_inbound,
    bench_command_tokenization,
    bench_send_macro_expiration,
    bench_auto_rvo_context_detection
);
criterion_main!(benches);
