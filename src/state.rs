use crate::config::Language;
use std::{collections::BTreeMap, sync::LazyLock};

const EN: &str = include_str!("../locales/en.json");
const RU: &str = include_str!("../locales/ru.json");
static ENGLISH: LazyLock<BTreeMap<String, String>> =
    LazyLock::new(|| serde_json::from_str(EN).expect("Invalid embedded English locale"));
static RUSSIAN: LazyLock<BTreeMap<String, String>> =
    LazyLock::new(|| serde_json::from_str(RU).expect("Invalid embedded Russian locale"));

pub fn tr<'a>(language: &Language, key: &'a str) -> &'a str {
    let strings = match language {
        Language::English => &*ENGLISH,
        Language::Russian => &*RUSSIAN,
    };
    strings
        .get(key)
        .or_else(|| ENGLISH.get(key))
        .map_or(key, String::as_str)
}

pub fn date(timestamp: u64) -> String {
    i64::try_from(timestamp)
        .ok()
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
        .map_or_else(
            || "—".into(),
            |time| {
                time.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M")
                    .to_string()
            },
        )
}

pub fn duration(seconds: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

pub const NAVIGATION: &[&str] = &[
    "dashboard",
    "strategies",
    "updates",
    "service",
    "lists",
    "diagnostics",
    "logs",
    "settings",
];

#[derive(Default)]
pub struct View {
    pub language: Language,
    pub page: i32,
    pub light: bool,
    pub close_to_tray: bool,
    pub restore_window: bool,
    pub tone: i32,
    pub busy: bool,
    pub progress: Option<f32>,
    pub status: String,
    pub service_status: String,
    pub installed: String,
    pub latest: String,
    pub strategy: String,
    pub uptime: String,
    pub summary: String,
    pub activity: String,
    pub details: String,
    pub details_warning: bool,
    pub subtitle: String,
    pub message: String,
    pub error: bool,
    pub technical: String,
    pub primary_release: String,
    pub confirmation: String,
    pub search: Option<String>,
    pub editor: Option<(String, bool)>,
    pub rows: Vec<Row>,
    pub headings: Vec<String>,
    pub severity: Option<String>,
    pub strategy_sort: i32,
    pub only_favorites: bool,
    pub list_split: bool,
    pub actions: Vec<Button>,
    pub tray: Vec<crate::system::tray::Item>,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Row {
    pub label: String,
    pub detail: String,
    pub key: String,
    pub selected: bool,
    pub second: String,
    pub third: String,
    pub badge: String,
    pub tone: i32,
    pub kind: &'static str,
    pub choices: Vec<String>,
    pub choice: i32,
    pub checked: bool,
    pub actions: Vec<Button>,
}

impl Row {
    pub fn new(
        label: impl Into<String>,
        detail: impl Into<String>,
        key: impl Into<String>,
        selected: bool,
    ) -> Self {
        Self {
            label: label.into(),
            detail: detail.into(),
            key: key.into(),
            selected,
            ..Default::default()
        }
    }

    pub fn columns(mut self, second: impl Into<String>, third: impl Into<String>) -> Self {
        self.second = second.into();
        self.third = third.into();
        self
    }

    pub fn badge(mut self, label: impl Into<String>, tone: i32) -> Self {
        self.badge = label.into();
        self.tone = tone;
        self
    }

    pub fn actions(mut self, actions: impl IntoIterator<Item = Button>) -> Self {
        self.actions.extend(actions);
        self
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Button {
    pub label: String,
    pub key: String,
    pub enabled: bool,
    pub primary: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn translation_resources_have_matching_keys() {
        assert_eq!(
            ENGLISH.keys().collect::<Vec<_>>(),
            RUSSIAN.keys().collect::<Vec<_>>()
        );
        assert_ne!(
            tr(&Language::English, "dashboard"),
            tr(&Language::Russian, "dashboard")
        );
    }
}
