use crate::utils::{extract_context, extract_type_only};
use colored::*;
use whatsapp_rust::types::message::MessageInfo;
use whatsapp_rust::wacore::proto_helpers::MessageExt as _;
use whatsapp_rust::waproto::whatsapp::Message;

const LABEL_WIDTH: usize = 11;

pub fn info(scope: &str, msg: impl std::fmt::Display) {
    println!("  {} {} {}", ">".cyan(), format!("[{scope}]").dimmed(), msg);
}

pub fn warn(scope: &str, msg: impl std::fmt::Display) {
    println!(
        "  {} {} {}",
        "!".yellow(),
        format!("[{scope}]").dimmed(),
        msg.to_string().yellow()
    );
}

pub fn error(scope: &str, msg: impl std::fmt::Display) {
    eprintln!(
        "  {} {} {}",
        "x".red(),
        format!("[{scope}]").dimmed(),
        msg.to_string().red()
    );
}

fn row(label: &str, value: impl std::fmt::Display) {
    println!(
        "  {:>width$} {}",
        format!("{label}:").dimmed(),
        value,
        width = LABEL_WIDTH
    );
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.replace('\n', " ; ");
    }
    let clipped: String = text.chars().take(max).collect();
    format!("{} ...", clipped.replace('\n', " ; "))
}

pub fn dump(info: &MessageInfo, msg: &Message) {
    let msg_type = extract_type_only(msg);
    let body = crate::utils::MessageExt::text_content(msg)
        .map(String::as_str)
        .unwrap_or("");
    let sender = info
        .source
        .sender_alt
        .as_ref()
        .map(|j| j.to_string())
        .unwrap_or(info.source.sender.to_string());

    println!();
    println!(
        "{} {} {}",
        chrono::Local::now().format("%H:%M:%S").to_string().dimmed(),
        "MESSAGE".bold().bright_cyan(),
        format!("[{msg_type}]").cyan()
    );

    row(
        "From",
        format!("{} ({})", info.push_name.bright_green(), sender.yellow()),
    );
    row("Chat", info.source.chat.to_string());
    row("ID", info.id.as_str());

    let display_body = if body.is_empty() {
        "-".dimmed().to_string()
    } else {
        truncate(body, 120).white().to_string()
    };
    row("Body", display_body);

    let base = msg.get_base_message();
    let is_vo = msg.is_view_once() || base.is_view_once();

    if let Some(img) = base.image_message.as_option() {
        let size = img.file_length.unwrap_or(0);
        let mime = img.mimetype.as_deref().unwrap_or("image/jpeg");
        row(
            "Media",
            format!(
                "[IMAGE] Image | {} bytes | {} | view_once: {}",
                size, mime, is_vo
            )
            .magenta(),
        );
        if let Some(caption) = &img.caption {
            row("Caption", caption.white());
        }
    } else if let Some(vid) = base.video_message.as_option() {
        let size = vid.file_length.unwrap_or(0);
        let mime = vid.mimetype.as_deref().unwrap_or("video/mp4");
        let sec = vid.seconds.unwrap_or(0);
        row(
            "Media",
            format!(
                "[VIDEO] Video | {} bytes | {} | {}s | view_once: {}",
                size, mime, sec, is_vo
            )
            .magenta(),
        );
        if let Some(caption) = &vid.caption {
            row("Caption", caption.white());
        }
    } else if let Some(audio) = base.audio_message.as_option() {
        let size = audio.file_length.unwrap_or(0);
        let mime = audio.mimetype.as_deref().unwrap_or("audio/ogg");
        let sec = audio.seconds.unwrap_or(0);
        row(
            "Media",
            format!(
                "[AUDIO] Audio | {} bytes | {} | {}s | view_once: {}",
                size, mime, sec, is_vo
            )
            .magenta(),
        );
    } else if let Some(doc) = base.document_message.as_option() {
        let size = doc.file_length.unwrap_or(0);
        let mime = doc
            .mimetype
            .as_deref()
            .unwrap_or("application/octet-stream");
        let name = doc.file_name.as_deref().unwrap_or("-");
        row(
            "Media",
            format!("[DOC] Document ({}) | {} bytes | {}", name, size, mime).magenta(),
        );
        if let Some(caption) = &doc.caption {
            row("Caption", caption.white());
        }
    } else if let Some(stk) = base.sticker_message.as_option() {
        let size = stk.file_length.unwrap_or(0);
        let mime = stk.mimetype.as_deref().unwrap_or("image/webp");
        row(
            "Media",
            format!("[STICKER] Sticker | {} bytes | {}", size, mime).magenta(),
        );
    }

    if let Some(proto) = base
        .protocol_message
        .as_option()
        .or_else(|| msg.protocol_message.as_option())
    {
        let t = proto
            .r#type
            .as_ref()
            .map(|x| format!("{:?}", x))
            .unwrap_or_else(|| "UNKNOWN".to_string());
        let target = proto
            .key
            .as_option()
            .and_then(|k| k.id.clone())
            .unwrap_or_else(|| "-".to_string());
        row(
            "Protocol",
            format!("type: {}, target_id: {}", t.yellow(), target.cyan()),
        );
    }

    if let Some(react) = base
        .reaction_message
        .as_option()
        .or_else(|| msg.reaction_message.as_option())
    {
        let emoji = react.text.as_deref().unwrap_or("");
        let target = react
            .key
            .as_option()
            .and_then(|k| k.id.clone())
            .unwrap_or_else(|| "-".to_string());
        row(
            "Reaction",
            format!("emoji: {}, target_id: {}", emoji, target.cyan()),
        );
    }

    if let Some(ctx) = extract_context(msg) {
        let has_reply = ctx.quoted_message.as_option().is_some();
        let has_meta =
            ctx.stanza_id.is_some() || ctx.participant.is_some() || ctx.expiration.is_some();

        if has_reply || has_meta {
            println!("  {}", "reply to:".dimmed());

            if let Some(quoted) = ctx.quoted_message.as_option() {
                let q_body = crate::utils::MessageExt::text_content(quoted)
                    .cloned()
                    .unwrap_or_default();
                let q_type = extract_type_only(quoted);
                let q_display = if q_body.is_empty() {
                    "-".dimmed().to_string()
                } else {
                    truncate(&q_body, 100).white().to_string()
                };
                row("Type", q_type.magenta());
                row("Text", q_display);
            }

            if let Some(part) = &ctx.participant {
                row("Sender", part.as_str());
            }

            if let Some(exp) = ctx.expiration {
                row("Expires", format!("{exp}s").yellow());
            }
        }
    }

    // Print raw message debug
    let raw_debug = format!("{:?}", msg);
    row("Raw Msg", truncate(&raw_debug, 200).dimmed());
}
