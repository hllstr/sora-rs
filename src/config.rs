use serde::{Deserialize, Serialize};
use std::fs;

#[derive(Debug, Serialize, Deserialize, Copy, Clone, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum BotMode {
    #[serde(rename = "self")]
    SelfMode,

    #[serde(rename = "public")]
    Public,
}

impl BotMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            BotMode::SelfMode => "self",
            BotMode::Public => "public",
        }
    }
}

impl From<BotMode> for u8 {
    #[inline]
    fn from(m: BotMode) -> Self {
        match m {
            BotMode::SelfMode => 0,
            BotMode::Public => 1,
        }
    }
}

impl From<u8> for BotMode {
    #[inline]
    fn from(v: u8) -> Self {
        match v {
            1 => BotMode::Public,
            _ => BotMode::SelfMode,
        }
    }
}

impl From<&str> for WarmupMode {
    fn from(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "normal" => WarmupMode::Normal,
            _ => WarmupMode::Off,
        }
    }
}

#[derive(Debug, Deserialize, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum WarmupMode {
    Normal,
    Off,
}

impl WarmupMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            WarmupMode::Normal => "normal",
            WarmupMode::Off => "off",
        }
    }
}

impl From<WarmupMode> for u8 {
    #[inline]
    fn from(m: WarmupMode) -> Self {
        match m {
            WarmupMode::Normal => 0,
            WarmupMode::Off => 1,
        }
    }
}

impl From<u8> for WarmupMode {
    #[inline]
    fn from(v: u8) -> Self {
        match v {
            1 => WarmupMode::Off,
            _ => WarmupMode::Normal,
        }
    }
}

#[derive(Debug, Deserialize, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PairingMethod {
    Qr,
    Code,
}

impl From<&str> for AutoreadMode {
    fn from(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "all" => AutoreadMode::All,
            "group" | "groups" => AutoreadMode::Group,
            "dm" | "chat" | "chats" | "private" => AutoreadMode::Dm,
            _ => AutoreadMode::Off,
        }
    }
}

#[derive(Debug, Default, Deserialize, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AutoreadMode {
    #[default]
    Off,
    All,
    Group,
    Dm,
}

impl AutoreadMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            AutoreadMode::Off => "off",
            AutoreadMode::All => "all",
            AutoreadMode::Group => "group",
            AutoreadMode::Dm => "dm",
        }
    }
}

impl From<AutoreadMode> for u8 {
    #[inline]
    fn from(m: AutoreadMode) -> Self {
        match m {
            AutoreadMode::Off => 0,
            AutoreadMode::All => 1,
            AutoreadMode::Group => 2,
            AutoreadMode::Dm => 3,
        }
    }
}

impl From<u8> for AutoreadMode {
    #[inline]
    fn from(v: u8) -> Self {
        match v {
            1 => AutoreadMode::All,
            2 => AutoreadMode::Group,
            3 => AutoreadMode::Dm,
            _ => AutoreadMode::Off,
        }
    }
}

impl From<&str> for WaLogLevel {
    fn from(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "error" => WaLogLevel::Error,
            "warn" => WaLogLevel::Warn,
            "info" => WaLogLevel::Info,
            "debug" => WaLogLevel::Debug,
            "trace" => WaLogLevel::Trace,
            _ => WaLogLevel::Off,
        }
    }
}

impl WaLogLevel {
    pub fn as_filter_str(&self) -> &'static str {
        match self {
            WaLogLevel::Off => "off",
            WaLogLevel::Error => "error",
            WaLogLevel::Warn => "warn",
            WaLogLevel::Info => "info",
            WaLogLevel::Debug => "debug",
            WaLogLevel::Trace => "trace",
        }
    }
}

#[derive(Debug, Default, Deserialize, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum WaLogLevel {
    #[default]
    Off,
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

#[derive(Deserialize, Serialize, Clone)]
pub struct AppConfig {
    pub prefixes: Vec<String>,
    pub session_path: String,
    pub custom_code: String,
    pub mode: BotMode,
    pub warmup: WarmupMode,
    #[serde(default)]
    pub autoread: AutoreadMode,
    pub pairing: PairingMethod,
    #[serde(default = "default_show_online")]
    pub show_online: bool,
    #[serde(default = "default_true")]
    pub store: bool,
    #[serde(default = "default_owner")]
    pub antidelete_target: String,
    #[serde(default = "default_owner")]
    pub antiviewonce_target: String,
    #[serde(default = "default_true")]
    pub auto_rvo: bool,
    #[serde(default)]
    pub wa_log_level: WaLogLevel,
    #[serde(default)]
    pub debug_dump: bool,
    #[serde(skip)]
    pub phone_number: String,
    #[serde(skip)]
    pub superuser: Vec<String>,
}

fn default_show_online() -> bool {
    true
}

fn default_true() -> bool {
    true
}

fn default_owner() -> String {
    "owner".to_string()
}

const DEFAULT_CONFIG_TOML: &str = r#"prefixes = ['"', "'"]
session_path = "database/session/whatsapp.db"
custom_code = "HELLSTAR"
mode = "self" #self, public
warmup = "normal" #off, normal
autoread = "off" #off, all, dm, group
pairing = "code" #qr, code
show_online = true
store = true # true, false
antidelete_target = "owner" # owner, chat, or phone number (e.g. 628xxx)
antiviewonce_target = "owner" # owner, chat, or phone number (e.g. 628xxx)
auto_rvo = true # true, false
wa_log_level = "off"
debug_dump = false # true = print every inbound message to console (costly, dev only)
"#;

impl AppConfig {
    pub fn load() -> anyhow::Result<Self> {
        dotenvy::dotenv().ok();
        let phone = match std::env::var("PHONE_NUMBER") {
            Ok(phone) => phone,
            Err(_) => {
                crate::logger::warn("config", "PHONE_NUMBER is not set in .env");
                std::process::exit(1);
            }
        };
        let su = std::env::var("SUPERUSER").ok();

        if !std::path::Path::new("Config.toml").exists() {
            fs::write("Config.toml", DEFAULT_CONFIG_TOML)?;
            crate::logger::warn(
                "config",
                "Config.toml not found, a default one has been generated. Please review it and restart.",
            );
            std::process::exit(1);
        }

        let toml_str = fs::read_to_string("Config.toml")?;
        let mut config: AppConfig = toml::from_str(&toml_str)?;
        config.superuser = if let Some(su_str) = su {
            su_str.split(',').map(|s| s.trim().to_string()).collect()
        } else {
            vec![]
        };
        config.phone_number = phone;
        Ok(config)
    }
}
