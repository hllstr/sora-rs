use crate::cmd;
use whatsapp_rust::wacore::proto_helpers::MessageExt as _;

cmd!(
    Resend,
    name: "resend",
    aliases: ["resendmsg", "resmsg"],
    category: "tools",
    execute: |ctx| {
        let is_owner = crate::handler::is_privileged(
            ctx.info.source.sender.user.as_str(),
            ctx.info,
            &ctx.state.config,
        )
        .await;

        let mut target_id: Option<String> = None;
        let mut target_dest = ctx.info.source.chat.clone();
        let mut iter = ctx.args.iter().peekable();

        while let Some(arg) = iter.next() {
            if *arg == "--to" || *arg == "-t" {
                if let Some(next) = iter.next()
                    && let Ok(jid) = next.parse::<whatsapp_rust::wacore_binary::Jid>()
                    && is_owner
                {
                    target_dest = jid;
                }
            } else if target_id.is_none() {
                target_id = Some(arg.to_string());
            }
        }

        if target_id.is_none()
            && let Some(ci) = crate::utils::extract_context(ctx.msg)
            && let Some(stanza_id) = &ci.stanza_id
        {
            target_id = Some(stanza_id.clone());
        }

        let Some(id) = target_id else {
            ctx.react("❔").await?;
            let help = "```STORE RESEND
------------
Usage:
  resend (reply to a message)
  resend <message_id>
  resend <message_id> -t <target_jid>

Aliases:
  resend, resendmsg, resmsg

Examples:
  resend (as reply)
  resend 3EB0XXXXX
  resend 3EB0XXXXX -t 123456789@s.whatsapp.net
```";
            ctx.reply(help).await?;
            return Ok(());
        };

        let chat_str = ctx.info.source.chat.to_string();

        let mut stored_opt = ctx.state.store.get(&chat_str, &id).await.ok().flatten();
        if stored_opt.is_none() && is_owner {
            stored_opt = ctx.state.store.get("", &id).await.ok().flatten();
        }

        let expiration = ctx.state.get_expiration(&target_dest.to_string());

        if let Some(stored) = stored_opt {
            ctx.react("🕒").await?;
            match crate::handler::resend_exact_message(
                &ctx.client,
                &target_dest,
                &stored,
                expiration,
            )
            .await
            {
                Ok(()) => {
                    ctx.react("✅").await?;
                }
                Err(e) => {
                    ctx.react("❌").await?;
                    ctx.reply(&format!("Failed to resend message: {}", e)).await?;
                }
            }
            return Ok(());
        }

        // Fallback: if message is not in store, but quoted in-memory message is present
        if let Some(ci) = crate::utils::extract_context(ctx.msg)
            && let Some(quoted) = ci.quoted_message.as_option()
        {
            ctx.react("🕒").await?;
            let target_msg = quoted.clone();
            let mut base = target_msg.get_base_message().clone();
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
            }
            match ctx.client.send_message(target_dest, base).await {
                Ok(_) => {
                    ctx.react("✅").await?;
                }
                Err(e) => {
                    ctx.react("❌").await?;
                    ctx.reply(&format!("Failed to resend quoted message: {}", e)).await?;
                }
            }
            return Ok(());
        }

        ctx.react("❌").await?;
        ctx.reply(&format!("Message \"{}\" not found in store.", id)).await?;
    }
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resend_command_metadata() {
        use crate::commands::cmd::Command;
        let cmd = Resend;
        assert_eq!(cmd.name(), "resend");
        assert_eq!(cmd.aliases(), &["resendmsg", "resmsg"]);
        assert_eq!(cmd.category(), "tools");
    }

    #[test]
    fn test_resend_argument_parsing() {
        let args = ["MSG_ID_123", "-t", "6289999@s.whatsapp.net"];
        let mut target_id: Option<String> = None;
        let mut target_dest: Option<whatsapp_rust::wacore_binary::Jid> = None;
        let mut iter = args.iter().peekable();

        while let Some(arg) = iter.next() {
            if *arg == "--to" || *arg == "-t" {
                if let Some(next) = iter.next()
                    && let Ok(jid) = next.parse::<whatsapp_rust::wacore_binary::Jid>()
                {
                    target_dest = Some(jid);
                }
            } else if target_id.is_none() {
                target_id = Some(arg.to_string());
            }
        }

        assert_eq!(target_id.as_deref(), Some("MSG_ID_123"));
        assert_eq!(
            target_dest.map(|j| j.to_string()),
            Some("6289999@s.whatsapp.net".to_string())
        );
    }
}
