use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AppLanguage {
    #[default]
    Auto,
    ZhCn,
    En,
}

static ACTIVE_LANG: AtomicU8 = AtomicU8::new(0); // 0 = Auto, 1 = ZhCn, 2 = En

pub fn set_language(lang: AppLanguage) {
    let code = match lang {
        AppLanguage::Auto => 0,
        AppLanguage::ZhCn => 1,
        AppLanguage::En => 2,
    };
    ACTIVE_LANG.store(code, Ordering::Relaxed);
}

pub fn is_chinese() -> bool {
    match ACTIVE_LANG.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => {
            let env_lang = std::env::var("LC_ALL")
                .or_else(|_| std::env::var("LC_MESSAGES"))
                .or_else(|_| std::env::var("LANG"))
                .unwrap_or_default()
                .to_ascii_lowercase();
            env_lang.starts_with("zh")
        }
    }
}

/// Returns localized string matching current UI language (`zh` vs `en`).
pub fn tr<'a>(zh: &'a str, en: &'a str) -> &'a str {
    if is_chinese() {
        zh
    } else {
        en
    }
}
