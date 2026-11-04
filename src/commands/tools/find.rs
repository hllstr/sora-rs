use crate::cmd;

cmd!(
    Find,
    name: "find",
    aliases: ["search", "query"],
    category: "tools",
    access: { owner_only: true },
    execute: |ctx| {
        let mut limit = 5usize;
        let mut chat_filter: Option<String> = None;
        let mut query_tokens = Vec::new();

        let mut iter = ctx.args.iter().peekable();
        while let Some(arg) = iter.next() {
            if *arg == "--here" || *arg == "-h" {
                chat_filter = Some(ctx.info.source.chat.to_string());
            } else if *arg == "--limit" || *arg == "-l" {
                if let Some(next) = iter.next()
                    && let Ok(val) = next.parse::<usize>()
                {
                    limit = val.clamp(1, 20);
                }
            } else {
                query_tokens.push(*arg);
            }
        }

        let query = query_tokens.join(" ").trim().to_string();
        if query.is_empty() {
            let help = "```STORE SEARCH
------------
Usage:
  find <query>
  find -h <query>
  find -l <1-20> <query>

Options:
  -h, --here     Filter results to current chat
  -l, --limit    Number of results to return (default: 5, max: 20)

Aliases:
  find, search, query

Examples:
  find hello
  find -h report
  find -l 10 invoice
```";
            ctx.reply(help).await?;
            return Ok(());
        }

        let results = ctx
            .state
            .store
            .search(&query, chat_filter.as_deref(), limit)
            .await?;

        if results.is_empty() {
            let msg = if let Some(chat) = chat_filter {
                format!("No messages found matching \"{}\" in chat {}.", query, chat)
            } else {
                format!("No messages found matching \"{}\" in store.", query)
            };
            ctx.reply(&msg).await?;
            return Ok(());
        }

        if results.len() == 1 && results[0].id.eq_ignore_ascii_case(&query) {
            let item = &results[0];
            let time_str = chrono::DateTime::from_timestamp(item.timestamp, 0)
                .map(|dt| dt.format("%Y-%m-%d %H:%M:%S UTC").to_string())
                .unwrap_or_else(|| "Unknown".to_string());

            let mut out = format!(
"```STORE MESSAGE DETAIL
--------------------
ID: {}
From: {} ({})
Chat: {}
Time: {}
Type: {}
View Once: {}
```",
                item.id,
                if item.push_name.is_empty() { "Unknown" } else { &item.push_name },
                item.sender,
                item.chat,
                time_str,
                item.message_type,
                if item.view_once == Some(true) { "Yes" } else { "No" }
            );

            if let Some(media) = &item.media {
                out.push_str("\n\n*Media Information*\n");
                if let Some(mime) = &media.mimetype {
                    out.push_str(&format!("* Mime: {}\n", mime));
                }
                if let Some(len) = media.file_length {
                    out.push_str(&format!("* Size: {} bytes\n", len));
                }
                if let Some(path) = &media.local_path {
                    out.push_str(&format!("* Local Cache: {}\n", path));
                }
                if let Some(cap) = &media.caption {
                    out.push_str(&format!("* Caption: {}\n", cap));
                }
            }

            if let Some(text) = &item.text {
                out.push_str(&format!("\n*Content:*\n{}", text));
            }

            out.push_str(&format!("\n\n_Tip: Use .resend {} to resend this exact message._", item.id));

            ctx.reply(&out).await?;
            return Ok(());
        }

        let mut out = format!(
"```STORE SEARCH RESULTS
--------------------
Query: \"{}\"
Results: {} found (limit: {})
```\n",
            query,
            results.len(),
            limit
        );

        for (idx, item) in results.iter().enumerate() {
            let time_str = chrono::DateTime::from_timestamp(item.timestamp, 0)
                .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
                .unwrap_or_else(|| "Unknown".to_string());

            let push_name = if item.push_name.is_empty() {
                "Unknown"
            } else {
                item.push_name.as_str()
            };

            let preview = if let Some(text) = &item.text {
                let clean = text.replace('\n', " ");
                if clean.chars().count() > 80 {
                    format!("{}...", clean.chars().take(80).collect::<String>())
                } else {
                    clean
                }
            } else if let Some(media) = &item.media && let Some(cap) = &media.caption {
                let clean = cap.replace('\n', " ");
                if clean.chars().count() > 80 {
                    format!("{}...", clean.chars().take(80).collect::<String>())
                } else {
                    clean
                }
            } else {
                format!("[{}]", item.message_type)
            };

            let media_tag = if let Some(media) = &item.media {
                if let Some(path) = &media.local_path {
                    format!(" | Media: cached ({})", path)
                } else if let Some(mime) = &media.mimetype {
                    format!(" | Media: {}", mime)
                } else {
                    " | Media: yes".to_string()
                }
            } else {
                String::new()
            };

            let vo_tag = if item.view_once == Some(true) {
                " [View Once]"
            } else {
                ""
            };

            out.push_str(&format!(
"*{}. [{}]* ({})\n* From: {} (`{}`)\n* Chat: `{}`\n* Content: {}{}{}\n\n",
                idx + 1,
                item.id,
                time_str,
                push_name,
                item.sender,
                item.chat,
                preview,
                vo_tag,
                media_tag
            ));
        }

        ctx.reply(out.trim_end()).await?;
    }
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_find_command_metadata() {
        use crate::commands::cmd::Command;
        let cmd = Find;
        assert_eq!(cmd.name(), "find");
        assert_eq!(cmd.aliases(), &["search", "query"]);
        assert_eq!(cmd.category(), "tools");
        assert!(cmd.access().owner_only);
    }
}
