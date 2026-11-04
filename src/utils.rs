use std::process::Stdio;
use std::sync::{Arc, LazyLock};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::Semaphore;
use whatsapp_rust::Jid;
use whatsapp_rust::client::Client;
use whatsapp_rust::waproto::whatsapp as wa;
use whatsapp_rust::waproto::whatsapp::Message;

use crate::state::AppState;

pub static EXTERNAL_CLI_CONCURRENCY: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(8));

pub trait MessageExt {
    fn get_expiration_timer(&self) -> Option<u32>;
    fn text_content(&self) -> Option<&String>;
}

impl MessageExt for Message {
    fn get_expiration_timer(&self) -> Option<u32> {
        if let Some(proto) = self.protocol_message.as_option()
            && let Some(exp) = proto.ephemeral_expiration
        {
            return Some(exp);
        }

        if self.conversation.is_some() {
            return Some(0);
        }

        let context = if let Some(m) = self.extended_text_message.as_option() {
            m.context_info.as_option()
        } else if let Some(m) = self.image_message.as_option() {
            m.context_info.as_option()
        } else if let Some(m) = self.video_message.as_option() {
            m.context_info.as_option()
        } else if let Some(m) = self.document_message.as_option() {
            m.context_info.as_option()
        } else if let Some(m) = self.sticker_message.as_option() {
            m.context_info.as_option()
        } else if let Some(m) = self.audio_message.as_option() {
            m.context_info.as_option()
        } else {
            None
        };
        context.map(|ctx| ctx.expiration.unwrap_or(0))
    }

    fn text_content(&self) -> Option<&String> {
        if let Some(t) = &self.conversation {
            return Some(t);
        }
        if let Some(m) = self.extended_text_message.as_option() {
            return m.text.as_ref();
        }
        if let Some(m) = self.image_message.as_option() {
            return m.caption.as_ref();
        }
        if let Some(m) = self.video_message.as_option() {
            return m.caption.as_ref();
        }
        if let Some(m) = self.document_message.as_option() {
            return m.caption.as_ref();
        }
        if let Some(m) = self.document_with_caption_message.as_option() {
            return m
                .message
                .as_option()
                .and_then(|nested| nested.document_message.as_option())
                .and_then(|doc| doc.caption.as_ref());
        }
        None
    }
}

pub fn extract_type_only(msg: &Message) -> &'static str {
    let base = whatsapp_rust::wacore::proto_helpers::MessageExt::get_base_message(msg);
    if base.conversation.is_some() {
        "conversation"
    } else if base.extended_text_message.as_option().is_some() {
        "extended_text"
    } else if base.image_message.as_option().is_some() {
        "image"
    } else if base.video_message.as_option().is_some() {
        "video"
    } else if base.audio_message.as_option().is_some() {
        "audio"
    } else if base.document_message.as_option().is_some()
        || base.document_with_caption_message.as_option().is_some()
    {
        "document"
    } else if base.sticker_message.as_option().is_some() {
        "sticker"
    } else if base.reaction_message.as_option().is_some()
        || msg.reaction_message.as_option().is_some()
    {
        "reaction"
    } else if base.protocol_message.as_option().is_some()
        || msg.protocol_message.as_option().is_some()
    {
        "protocol"
    } else if base.contact_message.as_option().is_some()
        || base.contacts_array_message.as_option().is_some()
    {
        "contact"
    } else if base.location_message.as_option().is_some()
        || base.live_location_message.as_option().is_some()
    {
        "location"
    } else if base.poll_creation_message.as_option().is_some()
        || base.poll_creation_message_v3.as_option().is_some()
    {
        "poll"
    } else {
        "unknown"
    }
}

pub fn extract_context(msg: &Message) -> Option<&whatsapp_rust::waproto::whatsapp::ContextInfo> {
    if let Some(ctx) = msg
        .extended_text_message
        .as_option()
        .and_then(|m| m.context_info.as_option())
    {
        return Some(ctx);
    }
    if let Some(ctx) = msg
        .image_message
        .as_option()
        .and_then(|m| m.context_info.as_option())
    {
        return Some(ctx);
    }
    if let Some(ctx) = msg
        .video_message
        .as_option()
        .and_then(|m| m.context_info.as_option())
    {
        return Some(ctx);
    }
    if let Some(ctx) = msg
        .sticker_message
        .as_option()
        .and_then(|m| m.context_info.as_option())
    {
        return Some(ctx);
    }
    if let Some(ctx) = msg
        .audio_message
        .as_option()
        .and_then(|m| m.context_info.as_option())
    {
        return Some(ctx);
    }
    if let Some(ctx) = msg
        .document_message
        .as_option()
        .and_then(|m| m.context_info.as_option())
    {
        return Some(ctx);
    }
    None
}

pub async fn get_media_bytes(state: Arc<AppState>, data: Vec<u8>) -> anyhow::Result<Vec<u8>> {
    if let Ok(str_val) = std::str::from_utf8(&data) {
        let trimmed_val = str_val.trim();
        if trimmed_val.starts_with("http") {
            let resp = state.http_client.get(trimmed_val).send().await?;
            return Ok(resp.bytes().await?.to_vec());
        }
        if tokio::fs::metadata(trimmed_val).await.is_ok() {
            return Ok(tokio::fs::read(trimmed_val).await?);
        }
    }
    Ok(data)
}

pub async fn generate_video_thumbnail(video_bytes: &[u8]) -> anyhow::Result<Vec<u8>> {
    let _permit = EXTERNAL_CLI_CONCURRENCY.acquire().await?;
    let data = Arc::new(video_bytes.to_vec());

    let mut child = Command::new("ffmpeg")
        .args([
            "-ss",
            "00:00:00",
            "-i",
            "pipe:0",
            "-vframes",
            "1",
            "-f",
            "image2",
            "-vf",
            "scale=160:-1",
            "-q:v",
            "2",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow::anyhow!("Failed to open stdin"))?;

    let writer_task = tokio::spawn(async move {
        let _ = stdin.write_all(&data).await;
        let _ = stdin.flush().await;
        drop(stdin);
    });

    let output = child.wait_with_output().await?;
    let _ = writer_task.await;

    if output.status.success() && !output.stdout.is_empty() {
        Ok(output.stdout)
    } else {
        Err(anyhow::anyhow!("ffmpeg: failed to generate thumbnail"))
    }
}

pub async fn send_warmup(
    client: Arc<Client>,
    chat_jid: Jid,
    msg_id: String,
    participant: Option<String>,
) -> anyhow::Result<()> {
    crate::logger::info("warmup", "sending warmup message");
    let warmup_msg = wa::Message {
        reaction_message: whatsapp_rust::buffa::MessageField::some(wa::message::ReactionMessage {
            key: whatsapp_rust::buffa::MessageField::some(wa::MessageKey {
                remote_jid: Some(chat_jid.to_string()),
                from_me: Some(false),
                id: Some(msg_id),
                participant,
            }),
            text: Some("".to_string()),
            sender_timestamp_ms: Some(chrono::Utc::now().timestamp_millis()),
            ..Default::default()
        }),
        ..Default::default()
    };

    client.send_message(chat_jid, warmup_msg).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_text_content_conversation() {
        let msg = Message {
            conversation: Some("Hello World".to_string()),
            ..Default::default()
        };
        assert_eq!(msg.text_content(), Some(&"Hello World".to_string()));
    }

    #[test]
    fn test_text_content_extended_text() {
        let msg = Message {
            extended_text_message: whatsapp_rust::buffa::MessageField::some(
                wa::message::ExtendedTextMessage {
                    text: Some("Extended Hello".to_string()),
                    ..Default::default()
                },
            ),
            ..Default::default()
        };
        assert_eq!(msg.text_content(), Some(&"Extended Hello".to_string()));
    }

    #[test]
    fn test_text_content_image_caption() {
        let msg = Message {
            image_message: whatsapp_rust::buffa::MessageField::some(wa::message::ImageMessage {
                caption: Some("Look at this picture".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            msg.text_content(),
            Some(&"Look at this picture".to_string())
        );
    }

    #[test]
    fn test_text_content_empty() {
        let msg = Message::default();
        assert_eq!(msg.text_content(), None);
    }

    #[test]
    fn test_get_expiration_timer() {
        let msg_conv = Message {
            conversation: Some("hi".to_string()),
            ..Default::default()
        };
        assert_eq!(msg_conv.get_expiration_timer(), Some(0));

        let msg_ephemeral = Message {
            protocol_message: whatsapp_rust::buffa::MessageField::some(
                wa::message::ProtocolMessage {
                    ephemeral_expiration: Some(86400),
                    ..Default::default()
                },
            ),
            ..Default::default()
        };
        assert_eq!(msg_ephemeral.get_expiration_timer(), Some(86400));
    }
}
