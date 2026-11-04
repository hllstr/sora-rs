use sora_on_rust::config::{
    AppConfig, AutoreadMode, BotMode, PairingMethod, WaLogLevel, WarmupMode,
};
use sora_on_rust::handler::{format_view_once_footer, is_context_view_once, resolve_destination};
use sora_on_rust::state::AppState;
use std::sync::Arc;
use whatsapp_rust::buffa::MessageField;
use whatsapp_rust::wacore_binary::Jid;
use whatsapp_rust::waproto::whatsapp as wa;

fn create_test_config() -> Arc<AppConfig> {
    Arc::new(AppConfig {
        prefixes: vec![".".to_string()],
        session_path: "temp/test_session.db".to_string(),
        custom_code: "sora".to_string(),
        mode: BotMode::Public,
        warmup: WarmupMode::Normal,
        autoread: AutoreadMode::Off,
        pairing: PairingMethod::Code,
        show_online: true,
        store: true,
        antidelete_target: "owner".to_string(),
        antiviewonce_target: "owner".to_string(),
        auto_rvo: true,
        wa_log_level: WaLogLevel::Off,
        debug_dump: false,
        phone_number: "628111222".to_string(),
        superuser: vec!["628111222".to_string()],
    })
}

#[tokio::test]
async fn test_auto_rvo_state_and_deduplication() {
    let config = create_test_config();
    let state = AppState::load(config);

    // Initial state reflects config
    assert!(state.get_auto_rvo());

    // Toggle off and on
    state.set_auto_rvo(false);
    assert!(!state.get_auto_rvo());
    state.set_auto_rvo(true);
    assert!(state.get_auto_rvo());

    // Deduplication check
    let msg_id = "VO_MSG_12345";
    assert!(!state.is_auto_rvo_processed(msg_id));

    state.mark_auto_rvo_processed(msg_id.to_string());
    assert!(state.is_auto_rvo_processed(msg_id));

    // Another ID is not marked
    assert!(!state.is_auto_rvo_processed("OTHER_MSG_99999"));
}

#[test]
fn test_auto_rvo_context_detection_variants() {
    // 1. Image view_once = true
    let ci_img = wa::ContextInfo {
        quoted_message: MessageField::some(wa::Message {
            image_message: MessageField::some(wa::message::ImageMessage {
                view_once: Some(true),
                url: Some("https://example.com/vo.jpg".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(is_context_view_once(&ci_img));

    // 2. Video view_once = true
    let ci_vid = wa::ContextInfo {
        quoted_message: MessageField::some(wa::Message {
            video_message: MessageField::some(wa::message::VideoMessage {
                view_once: Some(true),
                url: Some("https://example.com/vo.mp4".to_string()),
                seconds: Some(15),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(is_context_view_once(&ci_vid));

    // 3. Audio view_once = true
    let ci_audio = wa::ContextInfo {
        quoted_message: MessageField::some(wa::Message {
            audio_message: MessageField::some(wa::message::AudioMessage {
                view_once: Some(true),
                seconds: Some(5),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(is_context_view_once(&ci_audio));

    // 4. Normal image (view_once = false)
    let ci_img_norm = wa::ContextInfo {
        quoted_message: MessageField::some(wa::Message {
            image_message: MessageField::some(wa::message::ImageMessage {
                view_once: Some(false),
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(!is_context_view_once(&ci_img_norm));

    // 6. Text message without view_once
    let ci_text = wa::ContextInfo {
        quoted_message: MessageField::some(wa::Message {
            conversation: Some("ordinary message".to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(!is_context_view_once(&ci_text));
}

#[test]
fn test_view_once_footer_and_destination() {
    let config = create_test_config();
    let current_chat: Jid = "123456-group@g.us".parse().unwrap();

    let dest = resolve_destination("owner", &config, &current_chat);
    assert_eq!(dest, Some("628111222@s.whatsapp.net".parse().unwrap()));

    let dest_chat = resolve_destination("chat", &config, &current_chat);
    assert_eq!(dest_chat, Some(current_chat.clone()));

    let footer = format_view_once_footer(
        "628999888@s.whatsapp.net",
        "Alice",
        "123456-group@g.us",
        1700000000,
    );
    assert!(footer.contains("> *View Once Revealed*"));
    assert!(footer.contains("Alice (628999888@s.whatsapp.net)"));
    assert!(footer.contains("123456-group@g.us"));
}
