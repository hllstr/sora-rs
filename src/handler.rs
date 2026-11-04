use crate::config::{AppConfig, AutoreadMode, BotMode, PairingMethod, WarmupMode};
use crate::state::AppState;
use crate::store::types::StoredMessage;
use crate::utils::MessageExt;
use arc_swap::ArcSwap;
use base64::prelude::*;
use chrono::Utc;
use qr2term::print_qr;
use std::sync::Arc;
use std::sync::LazyLock;
use tokio::sync::Semaphore;
use whatsapp_rust::Jid;
use whatsapp_rust::UploadOptions;
use whatsapp_rust::client::Client;
use whatsapp_rust::wacore::download::MediaType;
use whatsapp_rust::wacore::proto_helpers::MessageExt as _;
use whatsapp_rust::wacore::stanza::GroupNotificationAction;
use whatsapp_rust::wacore::types::events::GroupUpdate;
use whatsapp_rust::wacore::types::events::InboundMessage;
use whatsapp_rust::wacore::types::events::PairingCode;
use whatsapp_rust::wacore::types::events::PairingQrCode;
use whatsapp_rust::wacore::types::message::MessageInfo;
use whatsapp_rust::wacore::{client::context::SendContextResolver, types::events::Event};
use whatsapp_rust::waproto::whatsapp::Message;

static SUPERUSER_LID: LazyLock<ArcSwap<Vec<String>>> =
    LazyLock::new(|| ArcSwap::from_pointee(Vec::new()));

static MESSAGE_CONCURRENCY: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(64));
static HEAVY_TASK_CONCURRENCY: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(8));

pub async fn event_handler(
    event: Arc<Event>,
    client: Arc<Client>,
    config: Arc<AppConfig>,
    state: Arc<AppState>,
) {
    match &*event {
        Event::Connected(_) => handle_connected(config, client, state).await,
        Event::Messages(batch) => {
            for InboundMessage { message, info, .. } in batch.iter() {
                if config.debug_dump {
                    crate::logger::dump(info, message);
                }
                handle_message(
                    Arc::clone(message),
                    Arc::clone(&client),
                    Arc::clone(&config),
                    Arc::clone(info),
                    Arc::clone(&state),
                )
                .await;
            }
        }
        Event::GroupUpdate(update) => handle_group_exp(update.clone(), state).await,
        Event::PairingCode(PairingCode { code, .. }) => {
            if config.pairing == PairingMethod::Code {
                crate::logger::info("pairing", format!("pair code: {}", code));
            }
        }
        Event::PairingQrCode(PairingQrCode { code, .. }) => {
            if config.pairing == PairingMethod::Qr
                && let Err(e) = print_qr(code)
            {
                crate::logger::error("pairing", format!("failed to print QR code: {}", e));
            }
        }
        _ => {}
    }
}

async fn handle_connected(config: Arc<AppConfig>, client: Arc<Client>, state: Arc<AppState>) {
    let current_name = client.push_name();
    if current_name.is_empty() {
        let _ = client.profile().set_push_name("sora-on-rust").await;
    }

    if state.get_show_online() {
        let _ = client.presence().set_available().await;
    } else {
        let _ = client.presence().set_unavailable().await;
    }
    let mut lids = vec![];
    for su_pn in &config.superuser {
        let found_lid = client.get_lid_for_phone(su_pn).await.map(|j| j.to_string());
        if let Some(lid) = found_lid {
            lids.push(lid);
        } else {
            crate::logger::warn(
                "startup",
                format!("unable to get LID for superuser: {}", su_pn),
            );
        }
    }
    SUPERUSER_LID.store(Arc::new(lids));
}

async fn handle_message(
    msg: Arc<whatsapp_rust::waproto::whatsapp::Message>,
    client: Arc<Client>,
    config: Arc<AppConfig>,
    info: Arc<MessageInfo>,
    state: Arc<AppState>,
) {
    let msg_timestamp = Utc::now() - info.timestamp;
    if msg_timestamp.to_std().unwrap_or_default() > state.start_time.elapsed() {
        return;
    }

    if let Some(exp) = msg.get_expiration_timer() {
        state.set_expiration(info.source.chat.to_string(), exp);
    }

    apply_autoread(&client, &info, &state).await;

    if state.get_store() {
        let store = Arc::clone(&state.store);
        let client_c = Arc::clone(&client);
        let state_c = Arc::clone(&state);
        let info_c = Arc::clone(&info);
        let msg_c = Arc::clone(&msg);
        tokio::spawn(async move {
            if let Err(e) = store.save(&info_c, &msg_c).await {
                crate::logger::error("store", format!("failed to save message: {}", e));
            }
            handle_media_auto_save(client_c, state_c, msg_c, info_c).await;
        });
    }

    // Handle Anti-Delete (Revoke ProtocolMessage)
    {
        let base_msg = msg.get_base_message();
        let proto_opt = msg
            .protocol_message
            .as_option()
            .or_else(|| base_msg.protocol_message.as_option());
        if let Some(proto) = proto_opt
            && proto.r#type
                == Some(whatsapp_rust::waproto::whatsapp::message::protocol_message::Type::REVOKE)
            && let Some(key) = proto.key.as_option()
            && let Some(target_id) = &key.id
        {
            let client_c = Arc::clone(&client);
            let state_c = Arc::clone(&state);
            let config_c = Arc::clone(&config);
            let info_c = Arc::clone(&info);
            let target_id_c = target_id.clone();
            let chat_override = key.remote_jid.clone();
            tokio::spawn(async move {
                handle_anti_delete(
                    client_c,
                    state_c,
                    config_c,
                    info_c,
                    target_id_c,
                    chat_override,
                )
                .await;
            });
        }
    }

    // Handle Auto-RVO (Automatically save and reveal view-once message when replied to)
    if state.get_auto_rvo()
        && let Some(ci) = crate::utils::extract_context(&msg)
    {
        let is_explicit_rvo_cmd = {
            if let Some(t) = crate::utils::MessageExt::text_content(&*msg) {
                let prefixes = state.get_prefixes();
                if let Some(p) = prefixes.iter().find(|p| t.starts_with(p.as_str())) {
                    let rest = t[p.len()..].trim_start();
                    let cmd = rest
                        .split_terminator(|c: char| c.is_whitespace())
                        .next()
                        .unwrap_or("");
                    cmd.eq_ignore_ascii_case("rvo")
                } else {
                    false
                }
            } else {
                false
            }
        };

        if !is_explicit_rvo_cmd {
            let client_c = Arc::clone(&client);
            let state_c = Arc::clone(&state);
            let config_c = Arc::clone(&config);
            let info_c = Arc::clone(&info);
            let ci_c = ci.clone();
            tokio::spawn(async move {
                handle_auto_rvo(client_c, state_c, config_c, info_c, ci_c).await;
            });
        }
    }

    let text = match crate::utils::MessageExt::text_content(&*msg) {
        Some(t) => t,
        None => return,
    };

    let prefixes = state.get_prefixes();
    let found_prefix = prefixes.iter().find(|p| text.starts_with(p.as_str()));
    let is_command = found_prefix.is_some();
    let prefix_len = found_prefix.map(|p| p.len()).unwrap_or(0);

    let needs_warmup = !is_command && state.get_warmup() != WarmupMode::Off;
    let needs_interceptors = !crate::commands::cmd::INTERCEPTORS.is_empty();
    if !is_command && !needs_interceptors && !needs_warmup {
        return;
    }

    let client_c = Arc::clone(&client);
    let state_c = Arc::clone(&state);
    let info_c = Arc::clone(&info);
    let msg_c = Arc::clone(&msg);
    let config_c = Arc::clone(&config);

    tokio::spawn(async move {
        let Some(text) = crate::utils::MessageExt::text_content(&*msg_c) else {
            return;
        };
        let base = &text[prefix_len..];
        let trimmed = base.trim_start();
        let raw_cmd = trimmed
            .split_terminator(|c: char| c.is_whitespace())
            .next()
            .unwrap_or("");
        let body = trimmed[raw_cmd.len()..].trim();

        let cmd_opt = if is_command {
            crate::commands::cmd::COMMAND_MAP.get(raw_cmd).or_else(|| {
                if raw_cmd.chars().any(|c| c.is_ascii_uppercase()) {
                    let lower = raw_cmd.to_ascii_lowercase();
                    crate::commands::cmd::COMMAND_MAP.get(&lower)
                } else {
                    None
                }
            })
        } else {
            None
        };

        let is_heavy = cmd_opt.is_some_and(|c| c.is_heavy());

        let _permit: tokio::sync::SemaphorePermit<'static> = if is_command && is_heavy {
            match tokio::time::timeout(
                std::time::Duration::from_secs(30),
                HEAVY_TASK_CONCURRENCY.acquire(),
            )
            .await
            {
                Ok(Ok(permit)) => permit,
                _ => {
                    crate::logger::warn(raw_cmd, "heavy task queue saturated, request timed out");
                    let _ = client_c
                        .send_message(
                            info_c.source.chat.clone(),
                            whatsapp_rust::waproto::whatsapp::Message {
                                conversation: Some(
                                    "Server is busy processing heavy tasks. Please try again shortly."
                                        .to_string(),
                                ),
                                ..Default::default()
                            },
                        )
                        .await;
                    return;
                }
            }
        } else {
            let Ok(permit) = MESSAGE_CONCURRENCY.acquire().await else {
                return;
            };
            permit
        };

        let args_vec: Vec<&str>;
        let args: &[&str] = if body.is_empty() {
            &[]
        } else {
            args_vec = body.split_whitespace().collect();
            &args_vec
        };

        let ctx = crate::commands::cmd::Context {
            client: Arc::clone(&client_c),
            msg: &msg_c,
            info: &info_c,
            state: Arc::clone(&state_c),
            args,
            body,
        };

        if needs_interceptors {
            for interceptor in crate::commands::cmd::INTERCEPTORS {
                if let Ok(true) = interceptor.intercept(ctx.clone()).await {
                    return;
                }
            }
        }

        if is_command {
            if let Some(cmd) = cmd_opt {
                let privileged =
                    is_privileged(info_c.source.sender.user.as_str(), &info_c, &config_c).await;

                if state_c.get_mode() == BotMode::SelfMode && !privileged {
                    return;
                }

                let access = cmd.access();

                if access.owner_only && !privileged {
                    let _ = ctx.reply("Owner only command.").await;
                    return;
                }

                if access.group_only && !info_c.source.is_group {
                    let _ = ctx.reply("This command only works in groups.").await;
                    return;
                }

                if access.dm_only && info_c.source.is_group {
                    let _ = ctx.reply("This command only works in DM.").await;
                    return;
                }

                if access.admin_only && !info_c.source.is_group {
                    let _ = ctx.reply("This command only works in groups.").await;
                    return;
                }

                if access.admin_only && !privileged && !is_group_admin(&client_c, &info_c).await {
                    let _ = ctx.reply("Admin only command.").await;
                    return;
                }

                let _ = client_c
                    .chatstate()
                    .send_composing(&info_c.source.chat)
                    .await;
                if let Err(e) = cmd.execute(ctx).await {
                    crate::logger::error(raw_cmd, format!("command error: {}", e));
                }
                let _ = client_c.chatstate().send_paused(&info_c.source.chat).await;
            }
        } else if needs_warmup {
            let chat_jid = info_c.source.chat.clone();
            let msg_id = info_c.id.clone();
            let sender_jid = info_c.source.sender.to_string();

            let _ = crate::utils::send_warmup(client_c, chat_jid, msg_id, Some(sender_jid)).await;
        }
    });
}

async fn apply_autoread(client: &Arc<Client>, info: &Arc<MessageInfo>, state: &Arc<AppState>) {
    if info.source.is_from_me {
        return;
    }

    let mode = state.get_autoread();
    let should_read = match mode {
        AutoreadMode::Off => false,
        AutoreadMode::All => true,
        AutoreadMode::Group => info.source.is_group,
        AutoreadMode::Dm => !info.source.is_group,
    };

    if !should_read {
        return;
    }

    let chat = info.source.chat.clone();
    let sender = if info.source.is_group {
        Some(info.source.sender.clone())
    } else {
        None
    };
    let msg_id = info.id.clone();
    let client_c = Arc::clone(client);

    tokio::spawn(async move {
        let sender_ref = sender.as_ref();
        if let Err(e) = client_c
            .mark_as_read(&chat, sender_ref, &[msg_id.as_str()])
            .await
        {
            crate::logger::error("autoread", format!("failed to mark as read: {}", e));
        }
    });
}

async fn handle_group_exp(update: GroupUpdate, state: Arc<AppState>) {
    if let GroupNotificationAction::Ephemeral {
        expiration,
        trigger: _,
    } = &update.action
    {
        state.set_expiration(update.group_jid.to_string(), *expiration);
    }
}

#[allow(clippy::unused_async)]
pub async fn is_privileged(sender: &str, info: &MessageInfo, config: &Arc<AppConfig>) -> bool {
    let me = info.source.is_from_me;
    let su = if info.source.sender.is_lid() {
        let lids = SUPERUSER_LID.load();
        lids.iter().any(|s| s == sender)
    } else {
        config.superuser.iter().any(|s| s == sender)
    };

    me || su
}

async fn is_group_admin(client: &Arc<Client>, info: &MessageInfo) -> bool {
    let Ok(metadata) = client.groups().get_metadata(&info.source.chat).await else {
        return false;
    };

    metadata
        .participants
        .iter()
        .find(|p| p.jid == info.source.sender)
        .is_some_and(|p| p.participant_type.is_admin())
}

async fn handle_media_auto_save(
    client: Arc<Client>,
    state: Arc<AppState>,
    msg: Arc<Message>,
    info: Arc<MessageInfo>,
) {
    let base = msg.get_base_message();
    let is_vo = msg.is_view_once() || base.is_view_once();

    let (download_res, media_type, ext, mimetype) =
        if let Some(img) = base.image_message.as_option() {
            let mime = img.mimetype.as_deref().unwrap_or("image/jpeg");
            let ext = if mime.contains("png") {
                "png"
            } else if mime.contains("webp") {
                "webp"
            } else {
                "jpg"
            };
            (
                Some(client.download(img).await),
                "image",
                ext,
                mime.to_string(),
            )
        } else if let Some(vid) = base.video_message.as_option() {
            let mime = vid.mimetype.as_deref().unwrap_or("video/mp4");
            (
                Some(client.download(vid).await),
                "video",
                "mp4",
                mime.to_string(),
            )
        } else if let Some(audio) = base.audio_message.as_option() {
            let mime = audio.mimetype.as_deref().unwrap_or("audio/ogg");
            let ext = if mime.contains("mp4") || mime.contains("m4a") {
                "m4a"
            } else if mime.contains("mpeg") || mime.contains("mp3") {
                "mp3"
            } else {
                "ogg"
            };
            (
                Some(client.download(audio).await),
                "audio",
                ext,
                mime.to_string(),
            )
        } else if let Some(doc) = base.document_message.as_option() {
            let mime = doc
                .mimetype
                .as_deref()
                .unwrap_or("application/octet-stream");
            let ext = doc
                .file_name
                .as_deref()
                .and_then(|f| f.rsplit('.').next())
                .unwrap_or("bin");
            (
                Some(client.download(doc).await),
                "document",
                ext,
                mime.to_string(),
            )
        } else if let Some(stk) = base.sticker_message.as_option() {
            (
                Some(client.download(stk).await),
                "sticker",
                "webp",
                "image/webp".to_string(),
            )
        } else {
            (None, "", "", String::new())
        };

    let Some(res) = download_res else {
        return;
    };
    match res {
        Ok(bytes) => {
            let dir = std::path::Path::new("database/store/media");
            if let Err(e) = tokio::fs::create_dir_all(dir).await {
                crate::logger::error("media", format!("failed to create media directory: {}", e));
                return;
            }

            let file_path = format!("database/store/media/{}.{}", info.id, ext);
            if let Err(e) = tokio::fs::write(&file_path, &bytes).await {
                crate::logger::error(
                    "media",
                    format!("failed to save media file {}: {}", file_path, e),
                );
                return;
            }

            crate::logger::info(
                "media",
                format!(
                    "[SAVE] Auto-saved media [{}] (ID: {}, {} bytes, mime: {}, view_once: {}) -> {}",
                    media_type,
                    info.id,
                    bytes.len(),
                    mimetype,
                    is_vo,
                    file_path
                ),
            );

            if let Err(e) = state.store.update_local_path(&info.id, &file_path).await {
                crate::logger::error("store", format!("failed to update store local_path: {}", e));
            }
        }
        Err(e) => {
            crate::logger::warn(
                "media",
                format!(
                    "Failed to auto-download media [{}] for {}: {}",
                    media_type, info.id, e
                ),
            );
        }
    }
}

async fn handle_anti_delete(
    client: Arc<Client>,
    state: Arc<AppState>,
    config: Arc<AppConfig>,
    info: Arc<MessageInfo>,
    target_id: String,
    chat_override: Option<String>,
) {
    if info.source.is_from_me {
        return;
    }

    let target_dest_str = state.get_antidelete_target();
    let Some(dest) = resolve_destination(&target_dest_str, &config, &info.source.chat) else {
        return;
    };

    let chat_str_owned = info.source.chat.to_string();
    let chat_str = chat_override.as_deref().unwrap_or(&chat_str_owned);

    // Defensive brief pause for any concurrent message store write
    tokio::time::sleep(tokio::time::Duration::from_millis(300)).await;

    let mut stored_opt = state.store.get(chat_str, &target_id).await.ok().flatten();
    if stored_opt.is_none() && chat_override.is_some() {
        let fallback_chat = info.source.chat.to_string();
        if fallback_chat != chat_str {
            stored_opt = state
                .store
                .get(&fallback_chat, &target_id)
                .await
                .ok()
                .flatten();
        }
    }
    if stored_opt.is_none() {
        stored_opt = state.store.get("", &target_id).await.ok().flatten();
    }

    let Some(stored) = stored_opt else {
        crate::logger::warn(
            "antidelete",
            format!(
                "Message {} not found in store for chat {}",
                target_id, chat_str
            ),
        );
        return;
    };

    let footer = format_deleted_footer(
        &stored.sender,
        &stored.push_name,
        &stored.chat,
        stored.timestamp,
    );

    if let Err(e) = send_retrieved_message(&client, &dest, &stored, &footer).await {
        crate::logger::error(
            "antidelete",
            format!("Failed to send deleted message to {}: {}", dest, e),
        );
    } else {
        crate::logger::info(
            "antidelete",
            format!(
                "Successfully recovered deleted message {} -> {}",
                target_id, dest
            ),
        );
    }
}

pub fn is_context_view_once(ci: &whatsapp_rust::waproto::whatsapp::ContextInfo) -> bool {
    let Some(quoted) = ci.quoted_message.as_option() else {
        return false;
    };
    let base = quoted.get_base_message();
    if quoted.is_view_once() || base.is_view_once() {
        return true;
    }
    if let Some(img) = quoted
        .image_message
        .as_option()
        .or_else(|| base.image_message.as_option())
        && img.view_once.unwrap_or(false)
    {
        return true;
    }
    if let Some(vid) = quoted
        .video_message
        .as_option()
        .or_else(|| base.video_message.as_option())
        && vid.view_once.unwrap_or(false)
    {
        return true;
    }
    if let Some(audio) = quoted
        .audio_message
        .as_option()
        .or_else(|| base.audio_message.as_option())
        && audio.view_once.unwrap_or(false)
    {
        return true;
    }
    false
}

async fn handle_auto_rvo(
    client: Arc<Client>,
    state: Arc<AppState>,
    config: Arc<AppConfig>,
    info: Arc<MessageInfo>,
    ci: whatsapp_rust::waproto::whatsapp::ContextInfo,
) {
    let stanza_id_opt = ci.stanza_id.clone();
    let is_quoted_vo = is_context_view_once(&ci);

    // If stanza_id is already processed recently, return early to prevent duplicates
    if let Some(id) = &stanza_id_opt
        && state.is_auto_rvo_processed(id)
    {
        return;
    }

    let chat_str = info.source.chat.to_string();

    // Look up in store if stanza_id is present
    let mut stored_opt = None;
    if let Some(id) = &stanza_id_opt {
        stored_opt = state.store.get(&chat_str, id).await.ok().flatten();
        if stored_opt.is_none() {
            stored_opt = state.store.get("", id).await.ok().flatten();
        }
    }

    let is_store_vo = stored_opt
        .as_ref()
        .and_then(|s| s.view_once)
        .unwrap_or(false);

    if !is_quoted_vo && !is_store_vo {
        return;
    }

    // Mark as processed
    if let Some(id) = &stanza_id_opt {
        state.mark_auto_rvo_processed(id.clone());
    }

    let target_id = stanza_id_opt.as_deref().unwrap_or("unknown");

    // 1. Auto-save media to database/store/media/ if not already saved
    if let Some(quoted) = ci.quoted_message.as_option() {
        let base = quoted.get_base_message();
        let (download_res, media_type, ext, mimetype) = if let Some(img) = base
            .image_message
            .as_option()
            .or_else(|| quoted.image_message.as_option())
        {
            let mime = img.mimetype.as_deref().unwrap_or("image/jpeg");
            let ext = if mime.contains("png") {
                "png"
            } else if mime.contains("webp") {
                "webp"
            } else {
                "jpg"
            };
            (
                Some(client.download(img).await),
                "image",
                ext,
                mime.to_string(),
            )
        } else if let Some(vid) = base
            .video_message
            .as_option()
            .or_else(|| quoted.video_message.as_option())
        {
            let mime = vid.mimetype.as_deref().unwrap_or("video/mp4");
            (
                Some(client.download(vid).await),
                "video",
                "mp4",
                mime.to_string(),
            )
        } else if let Some(audio) = base
            .audio_message
            .as_option()
            .or_else(|| quoted.audio_message.as_option())
        {
            let mime = audio.mimetype.as_deref().unwrap_or("audio/ogg");
            let ext = if mime.contains("mp4") || mime.contains("m4a") {
                "m4a"
            } else if mime.contains("mpeg") || mime.contains("mp3") {
                "mp3"
            } else {
                "ogg"
            };
            (
                Some(client.download(audio).await),
                "audio",
                ext,
                mime.to_string(),
            )
        } else {
            (None, "", "", String::new())
        };

        if let Some(Ok(bytes)) = download_res {
            let dir = std::path::Path::new("database/store/media");
            if let Ok(()) = tokio::fs::create_dir_all(dir).await {
                let file_path = format!("database/store/media/{}.{}", target_id, ext);
                if let Ok(()) = tokio::fs::write(&file_path, &bytes).await {
                    crate::logger::info(
                        "auto_rvo",
                        format!(
                            "[SAVE] Auto-saved view-once media [{}] (ID: {}, {} bytes, mime: {}) -> {}",
                            media_type,
                            target_id,
                            bytes.len(),
                            mimetype,
                            file_path
                        ),
                    );
                    if let Err(e) = state.store.update_local_path(target_id, &file_path).await {
                        crate::logger::error(
                            "store",
                            format!("failed to update store local_path: {}", e),
                        );
                    }
                    if let Some(id) = &stanza_id_opt
                        && let Ok(Some(refreshed)) = state.store.get(&chat_str, id).await
                    {
                        stored_opt = Some(refreshed);
                    }
                }
            }
        }
    }

    // 2. Reveal / forward to antiviewonce_target
    let target_dest_str = state.get_antiviewonce_target();
    let Some(dest) = resolve_destination(&target_dest_str, &config, &info.source.chat) else {
        return;
    };

    // If stored message is available in store, send via send_retrieved_message
    if let Some(stored) = &stored_opt {
        let footer = format_view_once_footer(
            &stored.sender,
            &stored.push_name,
            &stored.chat,
            stored.timestamp,
        );
        if let Ok(()) = send_retrieved_message(&client, &dest, stored, &footer).await {
            crate::logger::info(
                "auto_rvo",
                format!(
                    "[AUTO-RVO] Revealed view-once {} from store -> {}",
                    target_id, dest
                ),
            );
            return;
        }
    }

    // Fallback: send directly from quoted message
    if let Some(quoted) = ci.quoted_message.as_option() {
        let current_expiration = state.get_expiration(&dest.to_string());
        let apply_expiration = |context_info: &mut whatsapp_rust::buffa::MessageField<
            whatsapp_rust::waproto::whatsapp::ContextInfo,
        >| {
            if current_expiration > 0 {
                context_info.get_or_insert_default().expiration = Some(current_expiration);
            }
        };
        let mut target_msg = quoted.clone();
        let mut is_vo = false;

        let sender_jid = ci
            .participant
            .as_ref()
            .map(|p| p.to_string())
            .unwrap_or_else(|| info.source.sender.to_string());
        let footer = format_view_once_footer(
            &sender_jid,
            "",
            &info.source.chat.to_string(),
            whatsapp_rust::wacore::time::now_secs() as i64,
        );

        if let Some(img) = target_msg.image_message.as_option_mut() {
            if img.view_once.unwrap_or(false) || is_store_vo {
                img.view_once = Some(false);
                apply_expiration(&mut img.context_info);
                let existing = img.caption.take().unwrap_or_default();
                img.caption = Some(if existing.is_empty() {
                    footer
                } else {
                    format!("{}\n\n{}", existing, footer)
                });
                is_vo = true;
            }
        } else if let Some(vid) = target_msg.video_message.as_option_mut() {
            if vid.view_once.unwrap_or(false) || is_store_vo {
                vid.view_once = Some(false);
                apply_expiration(&mut vid.context_info);
                let existing = vid.caption.take().unwrap_or_default();
                vid.caption = Some(if existing.is_empty() {
                    footer
                } else {
                    format!("{}\n\n{}", existing, footer)
                });
                is_vo = true;
            }
        } else if let Some(audio) = target_msg.audio_message.as_option_mut()
            && (audio.view_once.unwrap_or(false) || is_store_vo)
        {
            audio.view_once = Some(false);
            apply_expiration(&mut audio.context_info);
            is_vo = true;
        }

        if is_vo && client.send_message(dest.clone(), target_msg).await.is_ok() {
            crate::logger::info(
                "auto_rvo",
                format!(
                    "[AUTO-RVO] Revealed view-once from quoted message -> {}",
                    dest
                ),
            );
        }
    }
}

pub fn resolve_destination(target: &str, config: &AppConfig, current_chat: &Jid) -> Option<Jid> {
    let t = target.trim();
    if t.is_empty()
        || matches!(
            t.to_lowercase().as_str(),
            "off" | "false" | "none" | "disabled"
        )
    {
        return None;
    }
    if matches!(t.to_lowercase().as_str(), "chat" | "current" | "here") {
        return Some(current_chat.clone());
    }
    if matches!(t.to_lowercase().as_str(), "owner" | "self") {
        let num_str = config.superuser.first().unwrap_or(&config.phone_number);
        let num = num_str.trim_start_matches('+').replace([' ', '-'], "");
        return format!("{}@s.whatsapp.net", num).parse().ok();
    }
    let normalized = t.trim_start_matches('+').replace([' ', '-'], "");
    if normalized.contains('@') {
        normalized.parse().ok()
    } else {
        format!("{}@s.whatsapp.net", normalized).parse().ok()
    }
}

pub fn format_deleted_footer(
    sender: &str,
    push_name: &str,
    chat: &str,
    sent_timestamp: i64,
) -> String {
    let time_str = chrono::DateTime::from_timestamp(sent_timestamp, 0)
        .map(|dt| dt.format("%Y-%m-%d %H:%M:%S UTC").to_string())
        .unwrap_or_else(|| "Unknown".to_string());
    let sender_display = if !push_name.is_empty() {
        format!("{} ({})", push_name, sender)
    } else {
        sender.to_string()
    };
    format!(
        "> *Deleted Message Detected*\n> *Sender:* {}\n> *Chat:* {}\n> *Sent Time:* {}",
        sender_display, chat, time_str
    )
}

pub fn format_view_once_footer(
    sender: &str,
    push_name: &str,
    chat: &str,
    sent_timestamp: i64,
) -> String {
    let time_str = chrono::DateTime::from_timestamp(sent_timestamp, 0)
        .map(|dt| dt.format("%Y-%m-%d %H:%M:%S UTC").to_string())
        .unwrap_or_else(|| "Unknown".to_string());
    let sender_display = if !push_name.is_empty() {
        format!("{} ({})", push_name, sender)
    } else {
        sender.to_string()
    };
    format!(
        "> *View Once Revealed*\n> *Sender:* {}\n> *Chat:* {}\n> *Sent Time:* {}",
        sender_display, chat, time_str
    )
}

pub async fn send_retrieved_message(
    client: &Arc<Client>,
    destination: &Jid,
    stored: &StoredMessage,
    footer: &str,
) -> anyhow::Result<()> {
    use whatsapp_rust::buffa::Message as _;

    if let Some(media) = &stored.media {
        let resolved_local_path = if let Some(path) = &media.local_path
            && tokio::fs::metadata(path).await.is_ok()
        {
            Some(path.clone())
        } else {
            let mut found = None;
            for ext in [
                "jpg", "jpeg", "png", "webp", "mp4", "ogg", "mp3", "pdf", "bin",
            ] {
                let p = format!("database/store/media/{}.{}", stored.id, ext);
                if std::path::Path::new(&p).exists() {
                    found = Some(p);
                    break;
                }
            }
            found
        };

        if let Some(path) = resolved_local_path {
            let bytes = tokio::fs::read(&path).await?;
            let mime = media.mimetype.as_deref().unwrap_or("");
            let original_caption = media.caption.as_deref().unwrap_or("");
            let caption = if original_caption.is_empty() {
                footer.to_string()
            } else {
                format!("{}\n\n{}", original_caption, footer)
            };

            if mime.starts_with("image") {
                let upload = client
                    .upload(bytes, MediaType::Image, UploadOptions::default())
                    .await?;
                let msg = whatsapp_rust::media::image_message(
                    upload,
                    whatsapp_rust::media::ImageOptions {
                        mimetype: Some(mime.to_string()),
                        caption: Some(caption),
                        ..Default::default()
                    },
                );
                client.send_message(destination.clone(), msg).await?;
                return Ok(());
            } else if mime.starts_with("video") {
                let upload = client
                    .upload(bytes, MediaType::Video, UploadOptions::default())
                    .await?;
                let msg = whatsapp_rust::media::video_message(
                    upload,
                    whatsapp_rust::media::VideoOptions {
                        mimetype: Some(mime.to_string()),
                        caption: Some(caption),
                        ..Default::default()
                    },
                );
                client.send_message(destination.clone(), msg).await?;
                return Ok(());
            } else if mime.starts_with("audio") {
                let upload = client
                    .upload(bytes, MediaType::Audio, UploadOptions::default())
                    .await?;
                let msg = whatsapp_rust::media::audio_message(
                    upload,
                    whatsapp_rust::media::AudioOptions {
                        mimetype: Some(mime.to_string()),
                        ptt: Some(true),
                        ..Default::default()
                    },
                );
                client.send_message(destination.clone(), msg).await?;
                let text_msg = Message {
                    conversation: Some(footer.to_string()),
                    ..Default::default()
                };
                let _ = client.send_message(destination.clone(), text_msg).await;
                return Ok(());
            } else {
                let upload = client
                    .upload(bytes, MediaType::Document, UploadOptions::default())
                    .await?;
                let msg = whatsapp_rust::media::document_message(
                    upload,
                    whatsapp_rust::media::DocumentOptions {
                        mimetype: Some(mime.to_string()),
                        caption: Some(caption),
                        ..Default::default()
                    },
                );
                client.send_message(destination.clone(), msg).await?;
                return Ok(());
            }
        }

        // Fallback: decode raw protobuf if available
        if let Some(raw) = &stored.raw_payload
            && let Ok(raw_bytes) = BASE64_STANDARD.decode(raw)
            && let Ok(proto_msg) = Message::decode_from_slice(&raw_bytes)
        {
            let mut base = proto_msg.get_base_message().clone();
            let mut media_found = false;

            if let Some(img) = base.image_message.as_option_mut() {
                img.view_once = Some(false);
                let old = img.caption.take().unwrap_or_default();
                let caption = if old.is_empty() {
                    footer.to_string()
                } else {
                    format!("{}\n\n{}", old, footer)
                };
                img.caption = Some(caption);
                media_found = true;
            } else if let Some(vid) = base.video_message.as_option_mut() {
                vid.view_once = Some(false);
                let old = vid.caption.take().unwrap_or_default();
                let caption = if old.is_empty() {
                    footer.to_string()
                } else {
                    format!("{}\n\n{}", old, footer)
                };
                vid.caption = Some(caption);
                media_found = true;
            } else if let Some(doc) = base.document_message.as_option_mut() {
                let old = doc.caption.take().unwrap_or_default();
                let caption = if old.is_empty() {
                    footer.to_string()
                } else {
                    format!("{}\n\n{}", old, footer)
                };
                doc.caption = Some(caption);
                media_found = true;
            } else if let Some(audio) = base.audio_message.as_option_mut() {
                audio.view_once = Some(false);
                media_found = true;
            }

            if media_found
                && client
                    .send_message(destination.clone(), base.clone())
                    .await
                    .is_ok()
            {
                if base.audio_message.as_option().is_some() {
                    let text_msg = Message {
                        conversation: Some(footer.to_string()),
                        ..Default::default()
                    };
                    let _ = client.send_message(destination.clone(), text_msg).await;
                }
                return Ok(());
            }
        }
    }

    // Text message
    if let Some(txt) = &stored.text {
        let full_text = if txt.is_empty() {
            footer.to_string()
        } else {
            format!("{}\n\n{}", txt, footer)
        };
        let text_msg = Message {
            conversation: Some(full_text),
            ..Default::default()
        };
        client.send_message(destination.clone(), text_msg).await?;
        return Ok(());
    }

    // Fallback: send footer with message type notice
    let fallback = format!("(Message type: {})\n\n{}", stored.message_type, footer);
    let text_msg = Message {
        conversation: Some(fallback),
        ..Default::default()
    };
    client.send_message(destination.clone(), text_msg).await?;
    Ok(())
}

pub async fn resend_exact_message(
    client: &Arc<Client>,
    destination: &Jid,
    stored: &StoredMessage,
    expiration: u32,
) -> anyhow::Result<()> {
    use whatsapp_rust::buffa::Message as _;
    use whatsapp_rust::waproto::whatsapp as wa;

    // 1. If stored message has media, prioritize uploading from local disk cache if available
    if let Some(media) = &stored.media {
        let resolved_local_path = if let Some(path) = &media.local_path
            && tokio::fs::metadata(path).await.is_ok()
        {
            Some(path.clone())
        } else {
            let mut found = None;
            for ext in [
                "jpg", "jpeg", "png", "webp", "mp4", "ogg", "mp3", "m4a", "pdf", "bin",
            ] {
                let p = format!("database/store/media/{}.{}", stored.id, ext);
                if std::path::Path::new(&p).exists() {
                    found = Some(p);
                    break;
                }
            }
            found
        };

        if let Some(path) = resolved_local_path {
            let bytes = tokio::fs::read(&path).await?;
            let mime = media.mimetype.as_deref().unwrap_or("");
            let original_caption = media.caption.clone();

            // Check if raw protobuf payload is available to preserve all exact flags & metadata
            if let Some(raw) = &stored.raw_payload
                && let Ok(raw_bytes) = BASE64_STANDARD.decode(raw)
                && let Ok(proto_msg) = Message::decode_from_slice(&raw_bytes)
            {
                let mut base = proto_msg.get_base_message().clone();
                let mut uploaded_and_sent = false;

                if base.image_message.as_option().is_some() {
                    let upload = client
                        .upload(bytes.clone(), MediaType::Image, UploadOptions::default())
                        .await?;
                    if let Some(img) = base.image_message.as_option_mut() {
                        img.url = Some(upload.url);
                        img.direct_path = Some(upload.direct_path);
                        img.media_key = Some(upload.media_key.to_vec());
                        img.file_sha256 = Some(upload.file_sha256.to_vec());
                        img.file_enc_sha256 = Some(upload.file_enc_sha256.to_vec());
                        img.file_length = Some(upload.file_length);
                        img.media_key_timestamp = Some(upload.media_key_timestamp);
                        img.view_once = Some(false);
                        if expiration > 0 {
                            img.context_info.get_or_insert_default().expiration = Some(expiration);
                        }
                        client.send_message(destination.clone(), base.clone()).await?;
                        uploaded_and_sent = true;
                    }
                } else if base.video_message.as_option().is_some() {
                    let upload = client
                        .upload(bytes.clone(), MediaType::Video, UploadOptions::default())
                        .await?;
                    if let Some(vid) = base.video_message.as_option_mut() {
                        vid.url = Some(upload.url);
                        vid.direct_path = Some(upload.direct_path);
                        vid.media_key = Some(upload.media_key.to_vec());
                        vid.file_sha256 = Some(upload.file_sha256.to_vec());
                        vid.file_enc_sha256 = Some(upload.file_enc_sha256.to_vec());
                        vid.file_length = Some(upload.file_length);
                        vid.media_key_timestamp = Some(upload.media_key_timestamp);
                        vid.streaming_sidecar = upload.streaming_sidecar;
                        vid.view_once = Some(false);
                        if expiration > 0 {
                            vid.context_info.get_or_insert_default().expiration = Some(expiration);
                        }
                        client.send_message(destination.clone(), base.clone()).await?;
                        uploaded_and_sent = true;
                    }
                } else if base.audio_message.as_option().is_some() {
                    let upload = client
                        .upload(bytes.clone(), MediaType::Audio, UploadOptions::default())
                        .await?;
                    if let Some(aud) = base.audio_message.as_option_mut() {
                        aud.url = Some(upload.url);
                        aud.direct_path = Some(upload.direct_path);
                        aud.media_key = Some(upload.media_key.to_vec());
                        aud.file_sha256 = Some(upload.file_sha256.to_vec());
                        aud.file_enc_sha256 = Some(upload.file_enc_sha256.to_vec());
                        aud.file_length = Some(upload.file_length);
                        aud.media_key_timestamp = Some(upload.media_key_timestamp);
                        aud.streaming_sidecar = upload.streaming_sidecar;
                        aud.view_once = Some(false);
                        if expiration > 0 {
                            aud.context_info.get_or_insert_default().expiration = Some(expiration);
                        }
                        client.send_message(destination.clone(), base.clone()).await?;
                        uploaded_and_sent = true;
                    }
                } else if base.sticker_message.as_option().is_some() {
                    let upload = client
                        .upload(bytes.clone(), MediaType::Sticker, UploadOptions::default())
                        .await?;
                    if let Some(stk) = base.sticker_message.as_option_mut() {
                        stk.url = Some(upload.url);
                        stk.direct_path = Some(upload.direct_path);
                        stk.media_key = Some(upload.media_key.to_vec());
                        stk.file_sha256 = Some(upload.file_sha256.to_vec());
                        stk.file_enc_sha256 = Some(upload.file_enc_sha256.to_vec());
                        stk.file_length = Some(upload.file_length);
                        if expiration > 0 {
                            stk.context_info.get_or_insert_default().expiration = Some(expiration);
                        }
                        client.send_message(destination.clone(), base.clone()).await?;
                        uploaded_and_sent = true;
                    }
                } else if base.document_message.as_option().is_some() {
                    let upload = client
                        .upload(bytes.clone(), MediaType::Document, UploadOptions::default())
                        .await?;
                    if let Some(doc) = base.document_message.as_option_mut() {
                        doc.url = Some(upload.url);
                        doc.direct_path = Some(upload.direct_path);
                        doc.media_key = Some(upload.media_key.to_vec());
                        doc.file_sha256 = Some(upload.file_sha256.to_vec());
                        doc.file_enc_sha256 = Some(upload.file_enc_sha256.to_vec());
                        doc.file_length = Some(upload.file_length);
                        doc.media_key_timestamp = Some(upload.media_key_timestamp);
                        if expiration > 0 {
                            doc.context_info.get_or_insert_default().expiration = Some(expiration);
                        }
                        client.send_message(destination.clone(), base.clone()).await?;
                        uploaded_and_sent = true;
                    }
                }

                if uploaded_and_sent {
                    return Ok(());
                }
            }

            // Fallback for media without raw_payload: build message directly
            if mime.starts_with("image") {
                let upload = client
                    .upload(bytes, MediaType::Image, UploadOptions::default())
                    .await?;
                let mut opts = whatsapp_rust::media::ImageOptions {
                    mimetype: Some(mime.to_string()),
                    caption: original_caption,
                    ..Default::default()
                };
                if expiration > 0 {
                    let ci = wa::ContextInfo {
                        expiration: Some(expiration),
                        ..Default::default()
                    };
                    opts.context_info = Some(Box::new(ci));
                }
                let msg = whatsapp_rust::media::image_message(upload, opts);
                client.send_message(destination.clone(), msg).await?;
                return Ok(());
            } else if mime.starts_with("video") {
                let upload = client
                    .upload(bytes, MediaType::Video, UploadOptions::default())
                    .await?;
                let mut opts = whatsapp_rust::media::VideoOptions {
                    mimetype: Some(mime.to_string()),
                    caption: original_caption,
                    duration_seconds: media.seconds,
                    ..Default::default()
                };
                if expiration > 0 {
                    let ci = wa::ContextInfo {
                        expiration: Some(expiration),
                        ..Default::default()
                    };
                    opts.context_info = Some(Box::new(ci));
                }
                let msg = whatsapp_rust::media::video_message(upload, opts);
                client.send_message(destination.clone(), msg).await?;
                return Ok(());
            } else if mime.starts_with("audio") {
                let upload = client
                    .upload(bytes, MediaType::Audio, UploadOptions::default())
                    .await?;
                let mut opts = whatsapp_rust::media::AudioOptions {
                    mimetype: Some(mime.to_string()),
                    duration_seconds: media.seconds,
                    ptt: Some(true),
                    ..Default::default()
                };
                if expiration > 0 {
                    let ci = wa::ContextInfo {
                        expiration: Some(expiration),
                        ..Default::default()
                    };
                    opts.context_info = Some(Box::new(ci));
                }
                let msg = whatsapp_rust::media::audio_message(upload, opts);
                client.send_message(destination.clone(), msg).await?;
                return Ok(());
            } else if mime.contains("webp") || stored.message_type == "sticker" {
                let upload = client
                    .upload(bytes, MediaType::Sticker, UploadOptions::default())
                    .await?;
                let ci = wa::ContextInfo {
                    expiration: if expiration > 0 { Some(expiration) } else { None },
                    ..Default::default()
                };
                let msg = Message {
                    sticker_message: whatsapp_rust::buffa::MessageField::some(
                        wa::message::StickerMessage {
                            url: Some(upload.url),
                            direct_path: Some(upload.direct_path),
                            media_key: Some(upload.media_key.to_vec()),
                            file_sha256: Some(upload.file_sha256.to_vec()),
                            file_enc_sha256: Some(upload.file_enc_sha256.to_vec()),
                            file_length: Some(upload.file_length),
                            mimetype: Some("image/webp".to_string()),
                            context_info: if expiration > 0 {
                                whatsapp_rust::buffa::MessageField::some(ci)
                            } else {
                                whatsapp_rust::buffa::MessageField::none()
                            },
                            ..Default::default()
                        },
                    ),
                    ..Default::default()
                };
                client.send_message(destination.clone(), msg).await?;
                return Ok(());
            } else {
                let upload = client
                    .upload(bytes, MediaType::Document, UploadOptions::default())
                    .await?;
                let mut opts = whatsapp_rust::media::DocumentOptions {
                    mimetype: Some(mime.to_string()),
                    caption: original_caption,
                    ..Default::default()
                };
                if expiration > 0 {
                    let ci = wa::ContextInfo {
                        expiration: Some(expiration),
                        ..Default::default()
                    };
                    opts.context_info = Some(Box::new(ci));
                }
                let msg = whatsapp_rust::media::document_message(upload, opts);
                client.send_message(destination.clone(), msg).await?;
                return Ok(());
            }
        }
    }

    // 2. Exact message decode from raw protobuf payload
    if let Some(raw) = &stored.raw_payload
        && let Ok(raw_bytes) = BASE64_STANDARD.decode(raw)
        && let Ok(proto_msg) = Message::decode_from_slice(&raw_bytes)
    {
        let mut base = proto_msg.get_base_message().clone();
        if let Some(img) = base.image_message.as_option_mut() {
            img.view_once = Some(false);
            if expiration > 0 {
                img.context_info.get_or_insert_default().expiration = Some(expiration);
            }
        } else if let Some(vid) = base.video_message.as_option_mut() {
            vid.view_once = Some(false);
            if expiration > 0 {
                vid.context_info.get_or_insert_default().expiration = Some(expiration);
            }
        } else if let Some(aud) = base.audio_message.as_option_mut() {
            aud.view_once = Some(false);
            if expiration > 0 {
                aud.context_info.get_or_insert_default().expiration = Some(expiration);
            }
        } else if expiration > 0
            && let Some(ext) = base.extended_text_message.as_option_mut()
        {
            ext.context_info.get_or_insert_default().expiration = Some(expiration);
        }
        client.send_message(destination.clone(), base).await?;
        return Ok(());
    }

    // 3. Fallback for text messages without raw_payload
    if let Some(txt) = &stored.text {
        let msg = if let Some(ctx_info) = &stored.context {
            let mut context = wa::ContextInfo {
                stanza_id: ctx_info.stanza_id.clone(),
                participant: ctx_info.participant.clone(),
                mentioned_jid: ctx_info.mentioned_jid.clone(),
                ..Default::default()
            };
            if expiration > 0 {
                context.expiration = Some(expiration);
            }
            Message {
                extended_text_message: whatsapp_rust::buffa::MessageField::some(
                    wa::message::ExtendedTextMessage {
                        text: Some(txt.clone()),
                        context_info: whatsapp_rust::buffa::MessageField::some(context),
                        ..Default::default()
                    },
                ),
                ..Default::default()
            }
        } else if expiration > 0 {
            let context = wa::ContextInfo {
                expiration: Some(expiration),
                ..Default::default()
            };
            Message {
                extended_text_message: whatsapp_rust::buffa::MessageField::some(
                    wa::message::ExtendedTextMessage {
                        text: Some(txt.clone()),
                        context_info: whatsapp_rust::buffa::MessageField::some(context),
                        ..Default::default()
                    },
                ),
                ..Default::default()
            }
        } else {
            Message {
                conversation: Some(txt.clone()),
                ..Default::default()
            }
        };
        client.send_message(destination.clone(), msg).await?;
        return Ok(());
    }

    anyhow::bail!("Cannot resend message: no media, payload, or text available")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_deleted_footer() {
        let footer = format_deleted_footer("628123@s.whatsapp.net", "Budi", "123@g.us", 1700000000);
        assert!(footer.contains("> *Deleted Message Detected*"));
        assert!(footer.contains("Budi (628123@s.whatsapp.net)"));
        assert!(footer.contains("123@g.us"));
    }

    #[test]
    fn test_format_view_once_footer() {
        let footer =
            format_view_once_footer("628123@s.whatsapp.net", "Budi", "123@g.us", 1700000000);
        assert!(footer.contains("> *View Once Revealed*"));
        assert!(footer.contains("Budi (628123@s.whatsapp.net)"));
    }

    #[test]
    fn test_resolve_destination() {
        let toml_str = r#"prefixes = [">"]
session_path = "db.sqlite"
custom_code = "ABC"
mode = "self"
warmup = "normal"
autoread = "off"
pairing = "code"
"#;
        let mut config: AppConfig = toml::from_str(toml_str).unwrap();
        config.superuser = vec!["62899999".to_string()];
        let current: Jid = "current@g.us".parse().unwrap();

        assert_eq!(resolve_destination("off", &config, &current), None);
        assert_eq!(resolve_destination("false", &config, &current), None);
        assert_eq!(resolve_destination("", &config, &current), None);
        assert_eq!(
            resolve_destination("chat", &config, &current),
            Some(current.clone())
        );
        assert_eq!(
            resolve_destination("owner", &config, &current),
            Some("62899999@s.whatsapp.net".parse().unwrap())
        );
        assert_eq!(
            resolve_destination("62812345", &config, &current),
            Some("62812345@s.whatsapp.net".parse().unwrap())
        );
    }

    #[test]
    fn test_is_context_view_once_detection() {
        use whatsapp_rust::buffa::MessageField;
        use whatsapp_rust::waproto::whatsapp as wa;

        let ci_img_vo = wa::ContextInfo {
            quoted_message: MessageField::some(wa::Message {
                image_message: MessageField::some(wa::message::ImageMessage {
                    view_once: Some(true),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(is_context_view_once(&ci_img_vo));

        let ci_vid_vo = wa::ContextInfo {
            quoted_message: MessageField::some(wa::Message {
                video_message: MessageField::some(wa::message::VideoMessage {
                    view_once: Some(true),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(is_context_view_once(&ci_vid_vo));

        let ci_audio_vo = wa::ContextInfo {
            quoted_message: MessageField::some(wa::Message {
                audio_message: MessageField::some(wa::message::AudioMessage {
                    view_once: Some(true),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(is_context_view_once(&ci_audio_vo));

        let ci_img_regular = wa::ContextInfo {
            quoted_message: MessageField::some(wa::Message {
                image_message: MessageField::some(wa::message::ImageMessage {
                    view_once: Some(false),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(!is_context_view_once(&ci_img_regular));

        let ci_text = wa::ContextInfo {
            quoted_message: MessageField::some(wa::Message {
                conversation: Some("plain text".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(!is_context_view_once(&ci_text));

        let ci_empty = wa::ContextInfo::default();
        assert!(!is_context_view_once(&ci_empty));
    }

    #[test]
    fn test_raw_payload_roundtrip_integrity() {
        use whatsapp_rust::buffa::Message as _;

        let original_msg = Message {
            conversation: Some("Exact content test payload".to_string()),
            ..Default::default()
        };

        let info = MessageInfo {
            id: "EXACT_TEST_001".to_string(),
            timestamp: Utc::now(),
            push_name: "ExactUser".to_string(),
            source: whatsapp_rust::wacore::types::message::MessageSource {
                chat: "123456@s.whatsapp.net".parse().unwrap(),
                sender: "123456@s.whatsapp.net".parse().unwrap(),
                ..Default::default()
            },
            ..Default::default()
        };

        let stored = StoredMessage::from_inbound(&info, &original_msg);
        assert!(stored.raw_payload.is_some());

        let raw_b64 = stored.raw_payload.unwrap();
        let decoded_bytes = BASE64_STANDARD.decode(&raw_b64).expect("valid base64");
        let decoded_msg = Message::decode_from_slice(&decoded_bytes).expect("valid protobuf");

        assert_eq!(decoded_msg.conversation.as_deref(), Some("Exact content test payload"));
    }
}
