use crate::cmd;
use crate::state::{ConfigKey, ConfigValue};

cmd!(
    Set,
    name: "set",
    aliases: ["setting"],
    category: "root",
    access: { owner_only: true },
    execute: |ctx| {
        if ctx.args.len() < 2 {
            ctx.react("❔").await?;
            return Ok(());
        }
        let key = ctx.args[0].to_lowercase();
        let val_str = ctx.args[1..].join(" ");

        let (toml_key, toml_val) = match key.as_str() {
            "mode" => {
                let _ = ctx.state.set_config(ConfigKey::Mode, ConfigValue::Text(val_str.clone()));
                ctx.react("✅").await?;
                ("mode", format!("\"{}\"", ctx.state.get_mode().as_str()))
            },
            "prefixes" | "prefix" => {
                let new_prefixes: Vec<String> = val_str.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                let _ = ctx.state.set_config(ConfigKey::Prefixes, ConfigValue::List(new_prefixes));
                ctx.react("✅").await?;
                let formatted = ctx.state.get_prefixes()
                    .iter()
                    .map(|p| format!("\"{}\"", p.replace('\\', "\\\\").replace('"', "\\\"")))
                    .collect::<Vec<_>>()
                    .join(", ");
                ("prefixes", format!("[{}]", formatted))
            },
            "warmup" => {
                let _ = ctx.state.set_config(ConfigKey::Warmup, ConfigValue::Text(val_str.clone()));
                ctx.react("✅").await?;
                ("warmup", format!("\"{}\"", ctx.state.get_warmup().as_str()))
            },
            "autoread" => {
                let _ = ctx.state.set_config(ConfigKey::Autoread, ConfigValue::Text(val_str.clone()));
                ctx.react("✅").await?;
                ("autoread", format!("\"{}\"", ctx.state.get_autoread().as_str()))
            },
            "show_online" => {
                let enabled = matches!(val_str.to_lowercase().as_str(), "on" | "true" | "yes" | "enable" | "enabled");
                let _ = ctx.state.set_config(ConfigKey::ShowOnline, ConfigValue::Bool(enabled));

                if enabled {
                    let _ = ctx.client.presence().set_available().await;
                } else {
                    let _ = ctx.client.presence().set_unavailable().await;
                }

                ctx.react("✅").await?;
                ("show_online", if enabled { "true".to_string() } else { "false".to_string() })
            },
            "store" => {
                let enabled = matches!(val_str.to_lowercase().as_str(), "on" | "true" | "yes" | "enable" | "enabled");
                let _ = ctx.state.set_config(ConfigKey::Store, ConfigValue::Bool(enabled));
                ctx.react("✅").await?;
                ("store", if enabled { "true".to_string() } else { "false".to_string() })
            },
            "antidelete" | "antidelete_target" => {
                let target = val_str.trim().to_string();
                let _ = ctx.state.set_config(ConfigKey::AntiDeleteTarget, ConfigValue::Text(target.clone()));
                ctx.react("✅").await?;
                ("antidelete_target", format!("\"{}\"", target))
            },
            "antiviewonce" | "antiviewonce_target" => {
                let target = val_str.trim().to_string();
                let _ = ctx.state.set_config(ConfigKey::AntiViewOnceTarget, ConfigValue::Text(target.clone()));
                ctx.react("✅").await?;
                ("antiviewonce_target", format!("\"{}\"", target))
            },
            "auto_rvo" | "autorvo" => {
                let enabled = matches!(val_str.to_lowercase().as_str(), "on" | "true" | "yes" | "enable" | "enabled");
                let _ = ctx.state.set_config(ConfigKey::AutoRvo, ConfigValue::Bool(enabled));
                ctx.react("✅").await?;
                ("auto_rvo", if enabled { "true".to_string() } else { "false".to_string() })
            },
            _ => {
                ctx.react("❔").await?;
                return Ok(());
            }
        };

        tokio::spawn(async move {
            let current = tokio::fs::read_to_string("Config.toml")
                .await
                .unwrap_or_default();
            let updated = update_toml_value(&current, toml_key, &toml_val);
            if let Err(e) = tokio::fs::write("Config.toml", updated).await {
                crate::logger::error("config", format!("unable to write Config.toml: {}", e));
            }
        });
    }
);

pub fn update_toml_value(content: &str, target_key: &str, new_value: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut found = false;

    for line in content.lines() {
        if let Some((k, rest)) = line.split_once('=')
            && k.trim() == target_key
        {
            found = true;
            let comment = find_comment_part(rest);
            let leading_spaces: String = k.chars().take_while(|c| c.is_whitespace()).collect();
            lines.push(format!(
                "{}{target_key} = {new_value}{comment}",
                leading_spaces
            ));
            continue;
        }
        lines.push(line.to_string());
    }

    if !found {
        lines.push(format!("{target_key} = {new_value}"));
    }

    let mut result = lines.join("\n");
    if content.ends_with('\n') {
        result.push('\n');
    }
    result
}

fn find_comment_part(rest: &str) -> String {
    let mut in_single_quote = false;
    let mut in_double_quote = false;
    let mut comment_start = None;

    for (i, ch) in rest.char_indices() {
        match ch {
            '\'' if !in_double_quote => in_single_quote = !in_single_quote,
            '"' if !in_single_quote => in_double_quote = !in_double_quote,
            '#' if !in_single_quote && !in_double_quote => {
                comment_start = Some(i);
                break;
            }
            _ => {}
        }
    }

    if let Some(idx) = comment_start {
        let before_comment = &rest[..idx];
        let trailing_spaces: String = before_comment
            .chars()
            .rev()
            .take_while(|c| c.is_whitespace())
            .collect();
        let trailing_spaces: String = trailing_spaces.chars().rev().collect();
        format!("{}{}", trailing_spaces, &rest[idx..])
    } else {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_update_toml_preserves_comments() {
        let original = r#"prefixes = ['"', "'"]
session_path = "database/session/whatsapp.db"
mode = "self" #self, public
warmup = "normal" #off, normal
show_online = true
"#;

        let updated = update_toml_value(original, "mode", "\"public\"");
        assert!(updated.contains(r#"mode = "public" #self, public"#));
        assert!(updated.contains(r#"warmup = "normal" #off, normal"#));
        assert!(updated.contains(r#"prefixes = ['"', "'"]"#));

        let updated2 = update_toml_value(&updated, "show_online", "false");
        assert!(updated2.contains("show_online = false"));
        assert!(updated2.contains(r#"mode = "public" #self, public"#));

        let updated3 = update_toml_value(&updated2, "store", "false");
        assert!(updated3.contains("store = false"));
    }

    #[test]
    fn test_update_toml_appends_missing_key() {
        let original = "mode = \"self\"\n";
        let updated = update_toml_value(original, "warmup", "\"off\"");
        assert!(updated.contains("mode = \"self\""));
        assert!(updated.contains("warmup = \"off\""));
    }
}
