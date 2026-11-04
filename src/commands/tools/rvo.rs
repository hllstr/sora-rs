use crate::cmd;
use whatsapp_rust::waproto::whatsapp as wa;

cmd!(
    Rvo,
    name: "rvo",
    aliases: [],
    category: "tools",
    execute: |ctx| {
        let Some(ci) = crate::utils::extract_context(ctx.msg) else {
            ctx.react("❔").await?;
            return Ok(());
        };

        let target_dest_str = ctx.state.get_antiviewonce_target();
        let target_dest = crate::handler::resolve_destination(
            &target_dest_str,
            &ctx.state.config,
            &ctx.info.source.chat,
        )
        .unwrap_or_else(|| ctx.info.source.chat.clone());

        if !do_reveal_view_once(&ctx, ci, &target_dest).await? {
            ctx.react("❔").await?;
        }
    }
);

async fn do_reveal_view_once(
    ctx: &crate::commands::cmd::Context<'_>,
    ci: &wa::ContextInfo,
    target_dest: &whatsapp_rust::wacore_binary::Jid,
) -> anyhow::Result<bool> {
    // 1. Try finding in store first by stanza_id
    if let Some(stanza_id) = &ci.stanza_id {
        let chat_str = ctx.info.source.chat.to_string();
        let mut stored_opt = ctx
            .state
            .store
            .get(&chat_str, stanza_id)
            .await
            .ok()
            .flatten();
        if stored_opt.is_none() {
            stored_opt = ctx.state.store.get("", stanza_id).await.ok().flatten();
        }
        if let Some(stored) = stored_opt {
            let footer = crate::handler::format_view_once_footer(
                &stored.sender,
                &stored.push_name,
                &stored.chat,
                stored.timestamp,
            );
            if crate::handler::send_retrieved_message(&ctx.client, target_dest, &stored, &footer)
                .await
                .is_ok()
            {
                crate::logger::info(
                    "rvo",
                    format!(
                        "Revealed view-once {} from store -> {}",
                        stanza_id, target_dest
                    ),
                );
                return Ok(true);
            }
        }
    }

    // 2. Fallback to quoted in-memory message if available
    let Some(quoted) = ci.quoted_message.as_option() else {
        return Ok(false);
    };

    let current_expiration = ctx.state.get_expiration(&target_dest.to_string());
    let apply_expiration =
        |context_info: &mut whatsapp_rust::buffa::MessageField<wa::ContextInfo>| {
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
        .unwrap_or_else(|| ctx.info.source.sender.to_string());
    let footer = crate::handler::format_view_once_footer(
        &sender_jid,
        "",
        &ctx.info.source.chat.to_string(),
        whatsapp_rust::wacore::time::now_secs() as i64,
    );

    if let Some(img) = target_msg.image_message.as_option_mut() {
        if img.view_once.unwrap_or(false) {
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
    } else if let Some(vid) = target_msg.video_message.as_option_mut()
        && vid.view_once.unwrap_or(false)
    {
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

    if is_vo {
        ctx.client
            .send_message(target_dest.clone(), target_msg)
            .await?;
        crate::logger::info(
            "rvo",
            format!("Revealed view-once from quoted message -> {}", target_dest),
        );
        return Ok(true);
    }

    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_reveal_view_once_image_flag_and_footer() {
        let mut img = wa::message::ImageMessage {
            url: Some("https://example.com/test.jpg".to_string()),
            caption: Some("Secret caption".to_string()),
            view_once: Some(true),
            ..Default::default()
        };

        let footer = "> *View Once Revealed*";
        assert_eq!(img.view_once, Some(true));

        if img.view_once.unwrap_or(false) {
            img.view_once = Some(false);
            let existing = img.caption.take().unwrap_or_default();
            img.caption = Some(format!("{}\n\n{}", existing, footer));
        }

        assert_eq!(img.view_once, Some(false));
        let caption = img.caption.unwrap();
        assert!(caption.starts_with("Secret caption\n\n"));
        assert!(caption.contains("> *View Once Revealed*"));
    }
}
