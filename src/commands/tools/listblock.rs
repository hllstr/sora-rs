use crate::cmd;

cmd!(
    ListBlock,
    name: "listblock",
    aliases: ["blocklist"],
    category: "tools",
    access: { owner_only: true },
    execute: |ctx| {
        match ctx.client.blocking().get_blocklist().await {
            Ok(list) if list.is_empty() => {
                ctx.reply("*No blocked contacts found*").await?;
            }
            Ok(list) => {
                let mut response = format!("*Blocklist ({})*\n\n", list.len());
                for entry in list {
                    response.push_str(&format!("* {}\n", entry.jid));
                }
                ctx.reply(response.trim()).await?;
            }
            Err(e) => {
                crate::logger::error("listblock", e);
                ctx.react("❌").await?;
            }
        }
    }
);
