//! Minimal localization layer.
//!
//! Two static dictionaries (`EN` and `RU`) hold `(key, value)` pairs sorted by key so that lookups
//! are a binary search. A missing key falls back to English, then to the key itself (with a single
//! warning in the log — never a panic).

use std::sync::Mutex;

use crate::config::Lang;

/// English dictionary, sorted by key.
pub static EN: &[(&str, &str)] = &[
    ("app.name", "fram"),
    ("client.conn_lost", "Connection to server lost"),
    ("client.connecting", "Connecting to fram server…"),
    ("client.detached", "Detached from server"),
    (
        "error.already_attached",
        "Another client is already attached",
    ),
    ("error.fatal", "Server error"),
    (
        "error.protocol_mismatch",
        "Protocol version mismatch; restart the server",
    ),
    ("pane.default_title", "Shell"),
    ("toast.pane_exited", "Shell exited"),
    ("toast.pty_write_failed", "Terminal write failed"),
    ("toast.resize_failed", "Terminal resize failed"),
];

/// Russian dictionary, sorted by key (same key set as [`EN`]).
pub static RU: &[(&str, &str)] = &[
    ("app.name", "fram"),
    ("client.conn_lost", "Соединение с сервером потеряно"),
    ("client.connecting", "Подключение к серверу fram…"),
    ("client.detached", "Отсоединено от сервера"),
    ("error.already_attached", "Уже подключён другой клиент"),
    ("error.fatal", "Ошибка сервера"),
    (
        "error.protocol_mismatch",
        "Несовместимая версия протокола; перезапустите сервер",
    ),
    ("pane.default_title", "Оболочка"),
    ("toast.pane_exited", "Оболочка завершена"),
    ("toast.pty_write_failed", "Ошибка записи в терминал"),
    ("toast.resize_failed", "Ошибка изменения размера терминала"),
];

/// Keys that were already reported as missing, so each key is logged only once.
static REPORTED_MISSING: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// Looks up `key` in `table` (which must be sorted by key).
pub fn lookup(table: &[(&'static str, &'static str)], key: &str) -> Option<&'static str> {
    table
        .binary_search_by(|(candidate, _)| candidate.cmp(&key))
        .ok()
        .map(|index| table[index].1)
}

/// Translates `key` for `lang`, falling back to English and finally to the key itself.
pub fn t(lang: Lang, key: &'static str) -> &'static str {
    let primary = match lang {
        Lang::En => EN,
        Lang::Ru => RU,
    };

    if let Some(value) = lookup(primary, key) {
        return value;
    }
    if let Some(value) = lookup(EN, key) {
        report_missing_once(lang, key);
        return value;
    }

    report_missing_once(lang, key);
    key
}

fn report_missing_once(lang: Lang, key: &'static str) {
    let mut reported = match REPORTED_MISSING.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if reported.contains(&key) {
        return;
    }
    reported.push(key);
    drop(reported);
    tracing::warn!(lang = lang.as_str(), key, "missing translation key");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_dictionary_invariants(table: &[(&'static str, &'static str)], name: &str) {
        for pair in table.windows(2) {
            assert!(
                pair[0].0 < pair[1].0,
                "{name} is not strictly sorted: {:?} must come before {:?}",
                pair[0].0,
                pair[1].0
            );
        }
        for (key, value) in table {
            assert!(!key.is_empty(), "{name} contains an empty key");
            assert!(!value.is_empty(), "{name} key {key:?} has an empty value");
            assert!(
                !value.trim().is_empty(),
                "{name} key {key:?} has a blank value"
            );
        }
    }

    #[test]
    fn dictionaries_are_sorted_and_non_empty() {
        assert_dictionary_invariants(EN, "EN");
        assert_dictionary_invariants(RU, "RU");
    }

    #[test]
    fn dictionaries_have_identical_key_sets() {
        let en_keys: Vec<&str> = EN.iter().map(|(k, _)| *k).collect();
        let ru_keys: Vec<&str> = RU.iter().map(|(k, _)| *k).collect();

        assert_eq!(en_keys, ru_keys);
    }

    #[test]
    fn dictionaries_have_no_duplicate_keys() {
        for table in [EN, RU] {
            let mut keys: Vec<&str> = table.iter().map(|(k, _)| *k).collect();
            keys.sort_unstable();
            let before = keys.len();
            keys.dedup();
            assert_eq!(keys.len(), before, "duplicate key found");
        }
    }

    #[test]
    fn translates_in_both_languages() {
        assert_eq!(t(Lang::En, "app.name"), "fram");
        assert_eq!(t(Lang::En, "client.conn_lost"), "Connection to server lost");
        assert_eq!(
            t(Lang::Ru, "client.conn_lost"),
            "Соединение с сервером потеряно"
        );
        assert_ne!(t(Lang::En, "error.fatal"), t(Lang::Ru, "error.fatal"));
    }

    #[test]
    fn missing_key_returns_the_key() {
        assert_eq!(t(Lang::En, "no.such.key"), "no.such.key");
        assert_eq!(t(Lang::Ru, "no.such.key"), "no.such.key");
    }

    #[test]
    fn missing_russian_key_falls_back_to_english() {
        let ru_partial: &[(&'static str, &'static str)] = &[("a", "А")];
        let en_full: &[(&'static str, &'static str)] = &[("a", "A"), ("b", "B")];

        assert_eq!(lookup(ru_partial, "a"), Some("А"));
        assert_eq!(lookup(ru_partial, "b"), None);
        let fallback = lookup(ru_partial, "b").or_else(|| lookup(en_full, "b"));
        assert_eq!(fallback, Some("B"));
    }

    #[test]
    fn lookup_finds_every_entry() {
        for (key, value) in EN {
            assert_eq!(lookup(EN, key), Some(*value));
        }
        for (key, value) in RU {
            assert_eq!(lookup(RU, key), Some(*value));
        }
    }
}
