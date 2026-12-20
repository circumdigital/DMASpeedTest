use dma_bench::{Algorithm, Mode};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::OnceLock};

type Catalog = HashMap<String, String>;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Locale {
    #[serde(rename = "zh_CN")]
    ZhCn,
    #[serde(rename = "zh_TW")]
    ZhTw,
    #[serde(rename = "ru_RU")]
    RuRu,
    #[serde(rename = "en_US", other)]
    EnUs,
}

impl Default for Locale {
    fn default() -> Self {
        sys_locale::get_locale()
            .as_deref()
            .map(Self::from_system_tag)
            .unwrap_or(Self::EnUs)
    }
}

impl Locale {
    pub const ALL: [(Self, &str); 4] = [
        (Self::EnUs, "language_en_us"),
        (Self::ZhCn, "language_zh_cn"),
        (Self::ZhTw, "language_zh_tw"),
        (Self::RuRu, "language_ru_ru"),
    ];

    fn from_system_tag(tag: &str) -> Self {
        let normalized = tag.trim().replace('_', "-").to_ascii_lowercase();
        let mut subtags = normalized.split('-');
        match subtags.next() {
            Some("zh") => {
                let subtags: Vec<_> = subtags.collect();
                if subtags.contains(&"hant") {
                    Self::ZhTw
                } else if subtags.contains(&"hans") {
                    Self::ZhCn
                } else if subtags.iter().any(|tag| matches!(*tag, "tw" | "hk" | "mo")) {
                    Self::ZhTw
                } else if subtags.iter().any(|tag| matches!(*tag, "cn" | "sg")) {
                    Self::ZhCn
                } else {
                    Self::EnUs
                }
            }
            Some("ru") => Self::RuRu,
            _ => Self::EnUs,
        }
    }

    pub fn text(self, key: &'static str) -> &'static str {
        self.catalog()
            .get(key)
            .or_else(|| Self::EnUs.catalog().get(key))
            .map_or(key, String::as_str)
    }

    pub fn mode(self, mode: Mode) -> &'static str {
        self.text(mode_key(mode))
    }

    pub fn algorithm(self, algorithm: Algorithm) -> &'static str {
        self.text(match algorithm {
            Algorithm::Auto => "algorithm_auto",
            Algorithm::AsyncNormal => "algorithm_async_normal",
            Algorithm::AsyncTiny => "algorithm_async_tiny",
            Algorithm::OldNormal => "algorithm_old_normal",
            Algorithm::OldTiny => "algorithm_old_tiny",
        })
    }

    pub fn format(self, key: &'static str, args: &[(&str, String)]) -> String {
        let mut rest = self.text(key);
        let mut rendered = String::new();
        while let Some((prefix, opening)) = rest.split_once('{') {
            rendered.push_str(prefix);
            let Some((name, tail)) = opening.split_once('}') else {
                rendered.push('{');
                rendered.push_str(opening);
                return rendered;
            };
            if let Some((_, value)) = args.iter().find(|(argument, _)| *argument == name) {
                rendered.push_str(value);
            } else {
                rendered.push('{');
                rendered.push_str(name);
                rendered.push('}');
            }
            rest = tail;
        }
        rendered.push_str(rest);
        rendered
    }

    fn catalog(self) -> &'static Catalog {
        static ZH_CN: OnceLock<Catalog> = OnceLock::new();
        static ZH_TW: OnceLock<Catalog> = OnceLock::new();
        static EN_US: OnceLock<Catalog> = OnceLock::new();
        static RU_RU: OnceLock<Catalog> = OnceLock::new();

        let (cache, json) = match self {
            Self::ZhCn => (&ZH_CN, include_str!("../../../assets/i18n/zh_CN.json")),
            Self::ZhTw => (&ZH_TW, include_str!("../../../assets/i18n/zh_TW.json")),
            Self::EnUs => (&EN_US, include_str!("../../../assets/i18n/en_US.json")),
            Self::RuRu => (&RU_RU, include_str!("../../../assets/i18n/ru_RU.json")),
        };
        cache.get_or_init(|| serde_json::from_str(json).expect("Invalid embedded language catalog"))
    }
}

pub const fn mode_key(mode: Mode) -> &'static str {
    match mode {
        Mode::Full => "mode_full",
        Mode::Speed => "mode_speed",
        Mode::Throughput => "mode_throughput",
        Mode::Stress => "mode_stress",
    }
}

pub enum Message {
    Text(&'static str),
    Value(&'static str, &'static str, String),
    Running(Mode),
}

impl Message {
    pub fn render(&self, locale: Locale) -> String {
        match self {
            Self::Text(key) => locale.text(key).to_owned(),
            Self::Value(key, name, value) => locale.format(key, &[(name, value.clone())]),
            Self::Running(mode) => {
                locale.format("running", &[("mode", locale.mode(*mode).to_owned())])
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Preferences;

    fn placeholders(template: &str) -> Vec<&str> {
        let mut names: Vec<_> = template
            .split('{')
            .skip(1)
            .filter_map(|part| part.split_once('}').map(|(name, _)| name))
            .collect();
        names.sort_unstable();
        names
    }

    #[test]
    fn catalogs_have_matching_keys_and_placeholders() {
        let english = Locale::EnUs.catalog();
        for (locale, _) in Locale::ALL {
            let catalog = locale.catalog();
            assert_eq!(catalog.len(), english.len(), "{locale:?}");
            for (key, source) in english {
                let translation = catalog
                    .get(key)
                    .unwrap_or_else(|| panic!("{locale:?}: {key}"));
                assert!(!translation.is_empty(), "{locale:?}: {key}");
                assert_eq!(
                    placeholders(translation),
                    placeholders(source),
                    "{locale:?}: {key}"
                );
            }
        }
    }

    #[test]
    fn locale_persists_and_legacy_settings_load() {
        let legacy: Preferences = serde_json::from_str(r#"{"auto_update":true}"#).unwrap();
        assert_eq!(legacy.locale, Locale::default());
        assert!(legacy.auto_update);
        for (locale, _) in Locale::ALL {
            let settings = Preferences {
                locale,
                auto_update: true,
                auto_app_update: false,
            };
            let json = serde_json::to_string(&settings).unwrap();
            let restored: Preferences = serde_json::from_str(&json).unwrap();
            assert_eq!(restored.locale, locale);
            assert!(restored.auto_update);
        }
    }

    #[test]
    fn system_languages_match_supported_catalogs() {
        for (tag, expected) in [
            ("zh-CN", Locale::ZhCn),
            ("zh_SG", Locale::ZhCn),
            ("zh-Hans", Locale::ZhCn),
            ("zh-Hans-TW", Locale::ZhCn),
            ("zh-TW", Locale::ZhTw),
            ("zh-HK", Locale::ZhTw),
            ("zh-MO", Locale::ZhTw),
            ("zh-Hant-CN", Locale::ZhTw),
            ("ru-RU", Locale::RuRu),
            ("ru_BY", Locale::RuRu),
            ("en-GB", Locale::EnUs),
            ("de-DE", Locale::EnUs),
            ("", Locale::EnUs),
        ] {
            assert_eq!(Locale::from_system_tag(tag), expected, "{tag}");
        }
    }
}
