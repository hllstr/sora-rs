use base64::prelude::*;
use serde::{Deserialize, Serialize};
use whatsapp_rust::buffa::Message as _;
use whatsapp_rust::types::message::MessageInfo;
use whatsapp_rust::waproto::whatsapp::Message;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StoredMessage {
    pub id: String,
    pub chat: String,
    pub sender: String,
    pub push_name: String,
    pub timestamp: i64,
    pub message_type: String,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub media: Option<StoredMedia>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<StoredProtocol>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub reaction: Option<StoredReaction>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<StoredContext>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub view_once: Option<bool>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_payload: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StoredMedia {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mimetype: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub direct_path: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_key: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_sha256: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_enc_sha256: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_length: Option<u64>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub seconds: Option<u32>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub view_once: Option<bool>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StoredProtocol {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol_type: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub ephemeral_expiration: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StoredReaction {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender_timestamp_ms: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StoredContext {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stanza_id: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub participant: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub quoted_text: Option<String>,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mentioned_jid: Vec<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub expiration: Option<u32>,
}

impl StoredMessage {
    pub fn from_inbound(info: &MessageInfo, msg: &Message) -> Self {
        use whatsapp_rust::wacore::proto_helpers::MessageExt as _;

        let id = info.id.to_string();
        let chat = info.source.chat.to_string();
        let sender = info.source.sender.to_string();
        let push_name = info.push_name.clone();
        let timestamp = info.timestamp.timestamp();

        let base = msg.get_base_message();
        let message_type = crate::utils::extract_type_only(msg).to_string();
        let text = crate::utils::MessageExt::text_content(msg).cloned();

        let mut media = None;
        let mut protocol = None;
        let mut reaction = None;

        let vo = msg.is_view_once() || base.is_view_once();
        let view_once = if vo { Some(true) } else { None };

        if let Some(img) = base.image_message.as_option() {
            media = Some(StoredMedia {
                mimetype: img.mimetype.clone(),
                url: img.url.clone(),
                direct_path: img.direct_path.clone(),
                media_key: img.media_key.as_ref().map(|k| BASE64_STANDARD.encode(k)),
                file_sha256: img.file_sha256.as_ref().map(|k| BASE64_STANDARD.encode(k)),
                file_enc_sha256: img
                    .file_enc_sha256
                    .as_ref()
                    .map(|k| BASE64_STANDARD.encode(k)),
                file_length: img.file_length,
                seconds: None,
                caption: img.caption.clone(),
                view_once,
                local_path: None,
            });
        } else if let Some(vid) = base.video_message.as_option() {
            media = Some(StoredMedia {
                mimetype: vid.mimetype.clone(),
                url: vid.url.clone(),
                direct_path: vid.direct_path.clone(),
                media_key: vid.media_key.as_ref().map(|k| BASE64_STANDARD.encode(k)),
                file_sha256: vid.file_sha256.as_ref().map(|k| BASE64_STANDARD.encode(k)),
                file_enc_sha256: vid
                    .file_enc_sha256
                    .as_ref()
                    .map(|k| BASE64_STANDARD.encode(k)),
                file_length: vid.file_length,
                seconds: vid.seconds,
                caption: vid.caption.clone(),
                view_once,
                local_path: None,
            });
        } else if let Some(aud) = base.audio_message.as_option() {
            media = Some(StoredMedia {
                mimetype: aud.mimetype.clone(),
                url: aud.url.clone(),
                direct_path: aud.direct_path.clone(),
                media_key: aud.media_key.as_ref().map(|k| BASE64_STANDARD.encode(k)),
                file_sha256: aud.file_sha256.as_ref().map(|k| BASE64_STANDARD.encode(k)),
                file_enc_sha256: aud
                    .file_enc_sha256
                    .as_ref()
                    .map(|k| BASE64_STANDARD.encode(k)),
                file_length: aud.file_length,
                seconds: aud.seconds,
                caption: None,
                view_once,
                local_path: None,
            });
        } else if let Some(doc) = base.document_message.as_option() {
            media = Some(StoredMedia {
                mimetype: doc.mimetype.clone(),
                url: doc.url.clone(),
                direct_path: doc.direct_path.clone(),
                media_key: doc.media_key.as_ref().map(|k| BASE64_STANDARD.encode(k)),
                file_sha256: doc.file_sha256.as_ref().map(|k| BASE64_STANDARD.encode(k)),
                file_enc_sha256: doc
                    .file_enc_sha256
                    .as_ref()
                    .map(|k| BASE64_STANDARD.encode(k)),
                file_length: doc.file_length,
                seconds: None,
                caption: doc.caption.clone(),
                view_once: None,
                local_path: None,
            });
        } else if let Some(stk) = base.sticker_message.as_option() {
            media = Some(StoredMedia {
                mimetype: stk.mimetype.clone(),
                url: stk.url.clone(),
                direct_path: stk.direct_path.clone(),
                media_key: stk.media_key.as_ref().map(|k| BASE64_STANDARD.encode(k)),
                file_sha256: stk.file_sha256.as_ref().map(|k| BASE64_STANDARD.encode(k)),
                file_enc_sha256: stk
                    .file_enc_sha256
                    .as_ref()
                    .map(|k| BASE64_STANDARD.encode(k)),
                file_length: stk.file_length,
                seconds: None,
                caption: None,
                view_once: None,
                local_path: None,
            });
        }

        if let Some(proto) = base
            .protocol_message
            .as_option()
            .or_else(|| msg.protocol_message.as_option())
        {
            let p_type = proto
                .r#type
                .as_ref()
                .map(|t| format!("{:?}", t))
                .or_else(|| Some("PROTOCOL".to_string()));
            let target_id = proto.key.as_option().and_then(|k| k.id.clone());

            protocol = Some(StoredProtocol {
                protocol_type: p_type,
                target_id,
                ephemeral_expiration: proto.ephemeral_expiration,
            });
        }

        if let Some(react) = msg.reaction_message.as_option() {
            let target_id = react.key.as_option().and_then(|k| k.id.clone());
            reaction = Some(StoredReaction {
                target_id,
                text: react.text.clone(),
                sender_timestamp_ms: react.sender_timestamp_ms,
            });
        }

        let context = crate::utils::extract_context(msg).map(|ctx| StoredContext {
            stanza_id: ctx.stanza_id.clone(),
            participant: ctx.participant.clone(),
            quoted_text: ctx
                .quoted_message
                .as_option()
                .and_then(|q| crate::utils::MessageExt::text_content(q).cloned()),
            mentioned_jid: ctx.mentioned_jid.clone(),
            expiration: ctx.expiration,
        });

        let has_structured_content =
            text.is_some() || media.is_some() || protocol.is_some() || reaction.is_some();
        let raw_payload = if view_once == Some(true) || !has_structured_content {
            let raw_bytes = msg.encode_to_vec();
            Some(BASE64_STANDARD.encode(&raw_bytes))
        } else {
            None
        };

        Self {
            id,
            chat,
            sender,
            push_name,
            timestamp,
            message_type,
            text,
            media,
            protocol,
            reaction,
            context,
            view_once,
            raw_payload,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_skip_none_serialization() {
        let msg = StoredMessage {
            id: "TEST1234".to_string(),
            chat: "1234@s.whatsapp.net".to_string(),
            sender: "1234@s.whatsapp.net".to_string(),
            push_name: "Tester".to_string(),
            timestamp: 1730000000,
            message_type: "conversation".to_string(),
            text: Some("Hello".to_string()),
            media: None,
            protocol: None,
            reaction: None,
            context: None,
            view_once: None,
            raw_payload: Some("AAAA".to_string()),
        };

        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"text\":\"Hello\""));
        assert!(json.contains("\"raw_payload\":\"AAAA\""));
        assert!(!json.contains("\"media\""));
        assert!(!json.contains("\"protocol\""));
        assert!(!json.contains("\"reaction\""));
        assert!(!json.contains("\"context\""));
        assert!(!json.contains("\"view_once\""));
    }
}
