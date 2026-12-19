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
    ("dialog.button.cancel", "Cancel"),
    ("dialog.button.save", "Save"),
    ("dialog.field.name_optional", "Name (optional)"),
    ("dialog.field.path", "Path"),
    ("dialog.field.title", "Title"),
    (
        "dialog.hint",
        "Tab/↑↓ switch field · Enter save · Esc cancel",
    ),
    ("dialog.new_workspace.title", "New workspace"),
    ("dialog.rename_pane.title", "Rename pane"),
    ("dialog.rename_tab.title", "Rename tab"),
    ("dialog.rename_workspace.title", "Rename workspace"),
    (
        "error.already_attached",
        "Another client is already attached",
    ),
    ("error.clipboard_copy_failed", "Failed to copy to clipboard"),
    (
        "error.clipboard_paste_failed",
        "Failed to read the clipboard",
    ),
    ("error.config_save_failed", "Failed to save configuration"),
    ("error.fatal", "Server error"),
    ("error.name_empty", "Name cannot be empty"),
    ("error.name_required", "Name is required"),
    ("error.pane_not_found", "Pane not found"),
    ("error.path_not_dir", "Path is not a directory"),
    ("error.path_not_found", "Path not found"),
    ("error.path_required", "Path is required"),
    (
        "error.protocol_mismatch",
        "Protocol version mismatch; restart the server",
    ),
    ("error.spawn_failed", "Failed to start shell"),
    ("error.state_save_failed", "Failed to save state"),
    ("error.tab_not_found", "Tab not found"),
    ("error.workspace_not_found", "Workspace not found"),
    ("menu.content.copy", "Copy"),
    ("menu.content.paste", "Paste"),
    ("menu.empty.new_floating", "New floating pane"),
    ("menu.empty.new_split_down", "New pane: split down"),
    ("menu.empty.new_split_right", "New pane: split right"),
    ("menu.pane.close", "Close pane"),
    ("menu.pane.make_floating", "Make floating"),
    ("menu.pane.rename", "Rename…"),
    ("menu.pane.split_down", "Split down"),
    ("menu.pane.split_right", "Split right"),
    ("menu.pane.tile_back", "Tile back"),
    ("menu.sidebar.add", "Add workspace…"),
    ("menu.sidebar.remove", "Remove workspace"),
    ("menu.sidebar.rename", "Rename workspace…"),
    ("menu.tab.close", "Close tab"),
    ("menu.tab.rename", "Rename tab…"),
    ("menu.tabs.new_floating", "New floating pane"),
    ("menu.tabs.new_tab", "New tab"),
    ("pane.default_title", "Shell"),
    ("pane.exited", "(exited)"),
    ("prefix.unknown", "Unknown prefix command"),
    ("settings.active_border", "Active border color"),
    ("settings.default_shell", "Default shell"),
    (
        "settings.error_color",
        "Invalid color: use a name or #rrggbb",
    ),
    ("settings.error_number", "Enter a whole number"),
    (
        "settings.error_prefix",
        "Invalid prefix chord, for example C-b",
    ),
    ("settings.error_range", "Value out of range"),
    (
        "settings.error_shell",
        "Shell path contains control characters",
    ),
    ("settings.hint_cancel", "Esc cancel"),
    ("settings.hint_navigate", "↑↓ field"),
    ("settings.hint_save", "Enter save"),
    ("settings.hint_toggle", "←→ change"),
    ("settings.inactive_border", "Inactive border color"),
    ("settings.language", "Interface language"),
    ("settings.min_pane_height", "Min pane height"),
    ("settings.min_pane_width", "Min pane width"),
    ("settings.on_close", "On close"),
    ("settings.prefix", "Prefix key"),
    ("settings.show_paths", "Show workspace paths"),
    ("settings.sidebar_width", "Sidebar width"),
    ("settings.title", "Settings"),
    ("settings.value_detach", "Detach"),
    ("settings.value_en", "English"),
    ("settings.value_no", "No"),
    ("settings.value_quit", "Quit server"),
    ("settings.value_ru", "Русский"),
    ("settings.value_yes", "Yes"),
    ("tab.default_title", "Tab"),
    ("toast.clipboard_empty", "Clipboard is empty"),
    ("toast.config_saved", "Settings saved"),
    ("toast.nothing_selected", "Nothing selected"),
    ("toast.pane_exited", "Shell exited"),
    ("toast.pty_write_failed", "Terminal write failed"),
    ("toast.resize_failed", "Terminal resize failed"),
    ("toast.state_repaired", "Saved state was repaired"),
    (
        "toast.state_reset",
        "Saved state was unreadable or outdated; started fresh",
    ),
    ("workspace.default_name", "workspace"),
];

/// Russian dictionary, sorted by key (same key set as [`EN`]).
pub static RU: &[(&str, &str)] = &[
    ("app.name", "fram"),
    ("client.conn_lost", "Соединение с сервером потеряно"),
    ("client.connecting", "Подключение к серверу fram…"),
    ("client.detached", "Отсоединено от сервера"),
    ("dialog.button.cancel", "Отмена"),
    ("dialog.button.save", "Сохранить"),
    ("dialog.field.name_optional", "Имя (необязательно)"),
    ("dialog.field.path", "Путь"),
    ("dialog.field.title", "Заголовок"),
    (
        "dialog.hint",
        "Tab/↑↓ — переключить поле · Enter — сохранить · Esc — отмена",
    ),
    ("dialog.new_workspace.title", "Новый воркспейс"),
    ("dialog.rename_pane.title", "Переименовать панель"),
    ("dialog.rename_tab.title", "Переименовать вкладку"),
    ("dialog.rename_workspace.title", "Переименовать воркспейс"),
    ("error.already_attached", "Уже подключён другой клиент"),
    (
        "error.clipboard_copy_failed",
        "Не удалось скопировать в буфер обмена",
    ),
    (
        "error.clipboard_paste_failed",
        "Не удалось прочитать буфер обмена",
    ),
    ("error.config_save_failed", "Не удалось сохранить настройки"),
    ("error.fatal", "Ошибка сервера"),
    ("error.name_empty", "Имя не может быть пустым"),
    ("error.name_required", "Укажите имя"),
    ("error.pane_not_found", "Панель не найдена"),
    ("error.path_not_dir", "Путь не является каталогом"),
    ("error.path_not_found", "Путь не найден"),
    ("error.path_required", "Укажите путь"),
    (
        "error.protocol_mismatch",
        "Несовместимая версия протокола; перезапустите сервер",
    ),
    ("error.spawn_failed", "Не удалось запустить оболочку"),
    ("error.state_save_failed", "Не удалось сохранить состояние"),
    ("error.tab_not_found", "Вкладка не найдена"),
    ("error.workspace_not_found", "Воркспейс не найден"),
    ("menu.content.copy", "Копировать"),
    ("menu.content.paste", "Вставить"),
    ("menu.empty.new_floating", "Новая плавающая панель"),
    ("menu.empty.new_split_down", "Новая панель: разделить вниз"),
    (
        "menu.empty.new_split_right",
        "Новая панель: разделить вправо",
    ),
    ("menu.pane.close", "Закрыть панель"),
    ("menu.pane.make_floating", "Сделать плавающей"),
    ("menu.pane.rename", "Переименовать…"),
    ("menu.pane.split_down", "Разделить вниз"),
    ("menu.pane.split_right", "Разделить вправо"),
    ("menu.pane.tile_back", "Вернуть в тайлинг"),
    ("menu.sidebar.add", "Добавить воркспейс…"),
    ("menu.sidebar.remove", "Удалить воркспейс"),
    ("menu.sidebar.rename", "Переименовать воркспейс…"),
    ("menu.tab.close", "Закрыть вкладку"),
    ("menu.tab.rename", "Переименовать вкладку…"),
    ("menu.tabs.new_floating", "Новая плавающая панель"),
    ("menu.tabs.new_tab", "Новая вкладка"),
    ("pane.default_title", "Оболочка"),
    ("pane.exited", "(завершено)"),
    ("prefix.unknown", "Неизвестная команда префикса"),
    ("settings.active_border", "Цвет рамки активной панели"),
    ("settings.default_shell", "Оболочка по умолчанию"),
    ("settings.error_color", "Неверный цвет: имя или #rrggbb"),
    ("settings.error_number", "Введите целое число"),
    (
        "settings.error_prefix",
        "Неверная комбинация префикса, например C-b",
    ),
    ("settings.error_range", "Значение вне диапазона"),
    (
        "settings.error_shell",
        "Путь к оболочке содержит управляющие символы",
    ),
    ("settings.hint_cancel", "Esc отмена"),
    ("settings.hint_navigate", "↑↓ поле"),
    ("settings.hint_save", "Enter сохранить"),
    ("settings.hint_toggle", "←→ изменить"),
    ("settings.inactive_border", "Цвет рамки неактивной панели"),
    ("settings.language", "Язык интерфейса"),
    ("settings.min_pane_height", "Мин. высота панели"),
    ("settings.min_pane_width", "Мин. ширина панели"),
    ("settings.on_close", "При закрытии"),
    ("settings.prefix", "Префиксная клавиша"),
    ("settings.show_paths", "Показывать пути"),
    ("settings.sidebar_width", "Ширина сайдбара"),
    ("settings.title", "Настройки"),
    ("settings.value_detach", "Отсоединить"),
    ("settings.value_en", "English"),
    ("settings.value_no", "Нет"),
    ("settings.value_quit", "Завершить сервер"),
    ("settings.value_ru", "Русский"),
    ("settings.value_yes", "Да"),
    ("tab.default_title", "Вкладка"),
    ("toast.clipboard_empty", "Буфер обмена пуст"),
    ("toast.config_saved", "Настройки сохранены"),
    ("toast.nothing_selected", "Ничего не выделено"),
    ("toast.pane_exited", "Оболочка завершена"),
    ("toast.pty_write_failed", "Ошибка записи в терминал"),
    ("toast.resize_failed", "Ошибка изменения размера терминала"),
    ("toast.state_repaired", "Сохранённое состояние исправлено"),
    (
        "toast.state_reset",
        "Сохранённое состояние повреждено или устарело; выполнен чистый запуск",
    ),
    ("workspace.default_name", "воркспейс"),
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
