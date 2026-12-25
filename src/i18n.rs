//! Minimal localization layer.
//!
//! Two static dictionaries (`EN` and `RU`) hold `(key, value)` pairs sorted by key so that lookups
//! are a binary search. A missing key falls back to English, then to the key itself (with a single
//! warning in the log — never a panic).

use std::sync::Mutex;

use crate::config::Lang;
use crate::model::{STARTUP_COMMAND_MAX_BYTES, StartupCommandError};

pub(crate) fn startup_command_error(lang: Lang, error: StartupCommandError) -> String {
    match error {
        StartupCommandError::ControlCharacter => t(lang, "error.startup_command_control").into(),
        StartupCommandError::TooLong => t(lang, "error.startup_command_too_long")
            .replace("{limit}", &STARTUP_COMMAND_MAX_BYTES.to_string()),
    }
}

/// English dictionary, sorted by key.
pub static EN: &[(&str, &str)] = &[
    ("app.name", "fram"),
    ("client.conn_lost", "Connection to server lost"),
    ("client.connecting", "Connecting to fram server…"),
    ("client.detached", "Detached from server"),
    ("dialog.button.cancel", "Cancel"),
    ("dialog.button.close", "Close"),
    ("dialog.button.no", "No"),
    ("dialog.button.save", "Save"),
    ("dialog.button.yes", "Yes"),
    (
        "dialog.confirm.close_pane",
        "Are you sure you want to close this pane?",
    ),
    (
        "dialog.confirm.close_tab",
        "Are you sure you want to close this tab?",
    ),
    (
        "dialog.confirm.remove_workspace",
        "Are you sure you want to remove this workspace?",
    ),
    (
        "dialog.confirm.stop_workspace_sessions",
        "Are you sure you want to stop all sessions in this workspace?",
    ),
    ("dialog.confirm.title", "Confirmation"),
    ("dialog.field.name_optional", "Name (optional)"),
    ("dialog.field.path", "Path"),
    ("dialog.field.startup_command", "Runs on restore or restart"),
    (
        "dialog.field.startup_command_delay",
        "Delay before running (ms)",
    ),
    ("dialog.field.title", "Title"),
    (
        "dialog.hint",
        "Tab/↑↓ switch field · Enter save · Esc cancel",
    ),
    ("dialog.new_workspace.title", "New workspace"),
    ("dialog.rename_pane.title", "Rename pane"),
    ("dialog.rename_tab.title", "Rename tab"),
    ("dialog.rename_workspace.title", "Rename workspace"),
    ("dialog.startup_command.placeholder", "e.g. npm run dev"),
    ("dialog.startup_command.title", "Startup command"),
    (
        "error.already_attached",
        "Another client is already attached",
    ),
    ("error.config_save_failed", "Failed to save configuration"),
    ("error.fatal", "Server error"),
    (
        "error.id_exhausted",
        "No more IDs available. Restart the server to recover.",
    ),
    (
        "error.input_too_large",
        "Input exceeds the 1 MiB message limit. Nothing was sent.",
    ),
    ("error.last_pane", "At least one tiled pane must remain"),
    ("error.last_tab", "Cannot close the last tab"),
    ("error.name_empty", "Name cannot be empty"),
    ("error.name_required", "Name is required"),
    ("error.pane_limit", "Pane limit reached ({limit} per tab)"),
    ("error.pane_not_found", "Pane not found"),
    ("error.path_not_dir", "Path is not a directory"),
    ("error.path_not_found", "Path not found"),
    ("error.path_required", "Path is required"),
    (
        "error.protocol_mismatch",
        "Protocol version mismatch; restart the server",
    ),
    ("error.spawn_failed", "Failed to start shell"),
    (
        "error.split_no_space",
        "Cannot split pane: not enough space",
    ),
    (
        "error.startup_command_control",
        "Command must be a single line without control characters",
    ),
    (
        "error.startup_command_delay",
        "Delay must be from 0 to 60000 milliseconds",
    ),
    (
        "error.startup_command_too_long",
        "Command is too long (maximum {limit} bytes)",
    ),
    ("error.state_save_failed", "Failed to save state"),
    ("error.tab_not_found", "Tab not found"),
    ("error.workspace_not_found", "Workspace not found"),
    (
        "help.guide.dialogs",
        "Enter saves a dialog, Esc cancels, and clicking the dimmed area outside a dialog closes it. Use Tab or the arrow keys to move between fields; Space or Alt+Down opens a list, Enter or Space picks an option and Esc closes it. Text fields support selection with Shift+arrows, Ctrl+A, copy/cut/paste with Ctrl+C/X/V, undo/redo with Ctrl+Z/Ctrl+Y and word movement with Ctrl+arrows. The settings screen shows the description of the active field above its footer; saving applies the changes immediately.",
    ),
    (
        "help.guide.floating",
        "Floating panes sit above the grid and keep their shell when tiled back. Drag the title text to move a pane and drag any border or corner to resize it; hold Ctrl while dragging the title and drop on a previewed edge or pane to dock it. Minimize to a chip in the bottom bar and click the chip to restore. The last tiled pane cannot be made floating.",
    ),
    (
        "help.guide.general",
        "fram is a terminal multiplexer: a background server keeps shells and layout alive while the client is attached. Most commands start with the prefix key (Ctrl+b by default): press it once, then the command key. Press it twice to send the prefix to the terminal, or Esc to cancel. Settings open from any context menu or the shortcut below.",
    ),
    (
        "help.guide.menus",
        "Right-click a pane, tab, workspace or empty space to open its context menu. Move with the arrow keys and run an item with Enter or Space. Hold Ctrl while choosing Exit to stop the server instead of detaching, and while restarting a shell to skip its startup command.",
    ),
    (
        "help.guide.mouse",
        "Click a pane to focus it and click a tab or workspace to select it. The mouse wheel scrolls pane scrollback, and dragging inside a pane selects text visually. With auto-focus enabled, moving the pointer over a pane focuses it. Hold Alt to bypass an application's mouse reporting; right-click opens fram menus or is forwarded when the pane application captures the mouse.",
    ),
    (
        "help.guide.panes",
        "Panes split a tab into a resizable grid. Split right or down, move focus with the arrow keys and drag shared borders to resize. Drag a pane title to detach it into a floating pane; double-click a title to zoom it. Right-click a pane border for rename, startup command, restart shell, zoom, float or close.",
    ),
    (
        "help.guide.tabs",
        "Each workspace has tabs in the bar above the panes. Create one with the + button or the shortcut below and switch with [ and ] or 1–9. Right-click a tab to rename, reorder, restart or close it; drag tabs to reorder, or use the close glyph or middle click. The last tab of a workspace cannot be closed.",
    ),
    (
        "help.guide.workspaces",
        "The left sidebar lists workspaces (project folders). Use its context menu to add, rename, remove or stop all sessions of a workspace. Drag items to reorder them, drag the sidebar edge to resize or collapse it, and click the arrow by the tab bar to expand it again. A pulsing dot marks workspaces with running shells.",
    ),
    ("help.section.dialogs", "Dialogs & settings"),
    ("help.section.floating", "Floating panes"),
    ("help.section.general", "Getting started"),
    ("help.section.menus", "Menus"),
    ("help.section.mouse", "Mouse"),
    ("help.section.panes", "Panes & splits"),
    ("help.section.tabs", "Tabs"),
    ("help.section.workspaces", "Workspaces"),
    ("help.tab.dialogs", "Dialogs"),
    ("help.tab.general", "General"),
    ("help.tab.menus", "Menus"),
    ("help.tab.mouse", "Mouse"),
    ("help.tab.panes", "Panes"),
    ("help.tab.tabs", "Tabs"),
    ("help.tab.workspaces", "Workspaces"),
    ("help.title", "Help"),
    ("hint.confirm.choose", "Choose"),
    ("hint.confirm.confirm", "Confirm"),
    ("hint.dialog.cancel", "Cancel"),
    ("hint.dialog.field", "Field"),
    ("hint.dialog.open_list", "Open list"),
    ("hint.dialog.save", "Save / OK"),
    ("hint.dropdown.choose", "Choose"),
    ("hint.dropdown.close", "Close"),
    ("hint.dropdown.confirm", "Confirm"),
    ("hint.help.close", "Close"),
    ("hint.help.prefix_cancel", "Cancel prefix"),
    ("hint.help.prefix_literal", "Send prefix to terminal"),
    ("hint.help.scroll", "Scroll"),
    ("hint.help.tabs", "Switch tab"),
    ("hint.menu.close", "Close"),
    ("hint.menu.run", "Run"),
    ("hint.menu.select", "Select"),
    ("hint.pane.close", "Close pane"),
    ("hint.pane.detach", "Detach"),
    ("hint.pane.float", "Float / tile back"),
    ("hint.pane.focus", "Focus pane"),
    ("hint.pane.minimize", "Minimize floating"),
    ("hint.pane.new_tab", "New tab"),
    ("hint.pane.settings", "Settings"),
    ("hint.pane.split_down", "Split down"),
    ("hint.pane.split_right", "Split right"),
    ("hint.pane.switch_tab", "Switch tab"),
    ("hint.pane.zoom", "Zoom pane"),
    ("hint.settings.list", "List"),
    ("hint.settings.save", "Save"),
    ("hint.sidebar.new_tab", "New tab"),
    ("hint.sidebar.new_workspace", "New workspace"),
    ("hint.sidebar.settings", "Settings"),
    ("hint.tabbar.new_floating", "New floating pane"),
    ("hint.tabbar.new_tab", "New tab"),
    ("hint.tabbar.select", "Select tab"),
    ("hint.tabbar.settings", "Settings"),
    ("hint.tabbar.switch", "Prev / next tab"),
    ("hint.workspace.new_tab", "New tab"),
    ("hint.workspace.new_workspace", "New workspace"),
    ("hint.workspace.settings", "Settings"),
    ("menu.control_click_hint", "Ctrl+Click"),
    ("menu.empty.new_floating", "New floating pane"),
    ("menu.empty.new_split_down", "New pane: split down"),
    ("menu.empty.new_split_right", "New pane: split right"),
    ("menu.exit", "Exit"),
    ("menu.exit_stop_server", "Exit and stop server"),
    ("menu.pane.close", "Close pane"),
    ("menu.pane.make_floating", "Make floating"),
    ("menu.pane.minimize", "Minimize"),
    ("menu.pane.rename", "Rename…"),
    ("menu.pane.restart_shell", "Restart shell"),
    (
        "menu.pane.restart_shell_without_command",
        "Restart shell without command",
    ),
    ("menu.pane.restore", "Restore"),
    ("menu.pane.set_startup_command", "Set startup command…"),
    ("menu.pane.split_down", "Split down"),
    ("menu.pane.split_right", "Split right"),
    ("menu.pane.tile_back", "Tile back"),
    ("menu.pane.unzoom", "Unzoom pane"),
    ("menu.pane.zoom", "Zoom pane"),
    ("menu.settings", "Settings"),
    ("menu.sidebar.add", "Add workspace…"),
    ("menu.sidebar.move_down", "Move down"),
    ("menu.sidebar.move_up", "Move up"),
    ("menu.sidebar.remove", "Remove workspace"),
    ("menu.sidebar.rename", "Rename workspace…"),
    ("menu.sidebar.stop_sessions", "Stop all sessions"),
    ("menu.tab.close", "Close tab"),
    ("menu.tab.move_left", "Move left"),
    ("menu.tab.move_right", "Move right"),
    ("menu.tab.rename", "Rename tab…"),
    ("menu.tab.restart_all", "Restart all"),
    (
        "menu.tab.restart_all_without_command",
        "Restart all without command",
    ),
    ("menu.tabs.new_floating", "New floating pane"),
    ("menu.tabs.new_tab", "New tab"),
    ("menu.title.floating", "Floating pane"),
    ("menu.title.pane", "Pane"),
    ("menu.title.tab", "Tab"),
    ("menu.title.tabs", "Tabs"),
    ("menu.title.workspace", "Workspace"),
    ("menu.title.workspace_item", "Workspace"),
    ("menu.title.workspaces", "Workspaces"),
    ("pane.default_title", "Shell"),
    ("pane.exited", "(exited)"),
    ("pane.zoomed_badge", " ZOOM "),
    ("prefix.unknown", "Unknown prefix command"),
    ("settings.accent_color", "Accent color"),
    ("settings.auto_focus", "Auto-focus on hover"),
    ("settings.border_color", "Border color"),
    ("settings.border_style", "Border style"),
    ("settings.color_black", "Black"),
    ("settings.color_blue", "Blue"),
    ("settings.color_cyan", "Cyan"),
    ("settings.color_darkgray", "Dark gray"),
    ("settings.color_gray", "Gray"),
    ("settings.color_green", "Green"),
    ("settings.color_lightblue", "Light blue"),
    ("settings.color_lightcyan", "Light cyan"),
    ("settings.color_lightgreen", "Light green"),
    ("settings.color_lightmagenta", "Light magenta"),
    ("settings.color_lightred", "Light red"),
    ("settings.color_lightyellow", "Light yellow"),
    ("settings.color_magenta", "Magenta"),
    ("settings.color_red", "Red"),
    ("settings.color_white", "White"),
    ("settings.color_yellow", "Yellow"),
    ("settings.cursor_style", "Cursor style"),
    ("settings.default_shell", "Default shell"),
    (
        "settings.desc.accent_color",
        "Accent color for the focused pane, active tab, selections and highlights.",
    ),
    (
        "settings.desc.auto_focus",
        "Focus a pane automatically when the mouse pointer moves over it.",
    ),
    (
        "settings.desc.border_color",
        "Base border color for panes, tabs, menus and dialogs.",
    ),
    (
        "settings.desc.border_style",
        "Corner shape of pane frames, dialogs, menus and other boxes.",
    ),
    (
        "settings.desc.cursor_style",
        "Shape and blink behavior of the terminal cursor.",
    ),
    (
        "settings.desc.default_shell",
        "Shell program used for new panes when no startup command is set.",
    ),
    (
        "settings.desc.floating_height",
        "Fixed height of floating panes in cells; leave empty or 0 to size automatically.",
    ),
    (
        "settings.desc.floating_width",
        "Fixed width of floating panes in cells; leave empty or 0 to size automatically.",
    ),
    (
        "settings.desc.language",
        "Interface language; applied after saving the settings.",
    ),
    (
        "settings.desc.min_pane_height",
        "Minimum height of a pane in cells (including its border).",
    ),
    (
        "settings.desc.min_pane_width",
        "Minimum width of a pane in cells (including its border).",
    ),
    (
        "settings.desc.on_close",
        "What happens to the server when the client closes: detach keeps panes running, quit stops the server.",
    ),
    (
        "settings.desc.prefix",
        "Key chord that starts fram commands, for example C-b. Press it twice to send it to the terminal.",
    ),
    (
        "settings.desc.show_paths",
        "Show each workspace's directory path in the sidebar.",
    ),
    (
        "settings.desc.sidebar_width",
        "Width of the workspaces sidebar in cells.",
    ),
    (
        "settings.desc.text_color",
        "Base text color; other interface colors are derived from it.",
    ),
    (
        "settings.desc.translate_hotkeys",
        "Map Russian-layout shortcut chords (Ctrl+ч) to their Latin keys (Ctrl+x) before running them.",
    ),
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
    ("settings.floating_height", "Floating height"),
    ("settings.floating_unset", "off"),
    ("settings.floating_width", "Floating width"),
    ("settings.language", "Interface language"),
    ("settings.min_pane_height", "Min pane height"),
    ("settings.min_pane_width", "Min pane width"),
    ("settings.on_close", "On close"),
    ("settings.prefix", "Prefix key"),
    ("settings.show_paths", "Show workspace paths"),
    ("settings.sidebar_width", "Sidebar width"),
    ("settings.text_color", "Text color"),
    ("settings.title", "Settings"),
    ("settings.translate_hotkeys", "Translate shortcuts RU to EN"),
    ("settings.value_border_rounded", "Rounded"),
    ("settings.value_border_square", "Square"),
    ("settings.value_cursor_beam", "Beam"),
    ("settings.value_cursor_beam_blink", "Beam (blinking)"),
    ("settings.value_cursor_block", "Block"),
    ("settings.value_cursor_block_blink", "Block (blinking)"),
    ("settings.value_cursor_underline", "Underline"),
    (
        "settings.value_cursor_underline_blink",
        "Underline (blinking)",
    ),
    ("settings.value_detach", "Detach"),
    ("settings.value_en", "English"),
    ("settings.value_no", "No"),
    ("settings.value_quit", "Quit server"),
    ("settings.value_ru", "Русский"),
    ("settings.value_yes", "Yes"),
    ("tab.default_title", "Tab"),
    ("toast.config_saved", "Settings saved"),
    ("toast.config_warning", "Configuration adjusted"),
    ("toast.pane_exited", "Shell exited"),
    (
        "toast.pty_closed",
        "Terminal input is closed. Input was lost.",
    ),
    (
        "toast.pty_full",
        "Terminal input queue is full. Check your last input.",
    ),
    ("toast.pty_write_failed", "Terminal write failed"),
    ("toast.resize_failed", "Terminal resize failed"),
    (
        "toast.startup_rejected",
        "Could not queue the startup command.",
    ),
    (
        "toast.state_read_only",
        "Could not safely restore state. Layout changes will not be saved.",
    ),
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
    ("dialog.button.close", "Закрыть"),
    ("dialog.button.no", "Нет"),
    ("dialog.button.save", "Сохранить"),
    ("dialog.button.yes", "Да"),
    (
        "dialog.confirm.close_pane",
        "Вы действительно хотите удалить панель?",
    ),
    (
        "dialog.confirm.close_tab",
        "Вы действительно хотите удалить вкладку?",
    ),
    (
        "dialog.confirm.remove_workspace",
        "Вы действительно хотите удалить воркспейс?",
    ),
    (
        "dialog.confirm.stop_workspace_sessions",
        "Вы действительно хотите остановить все сессии в этом воркспейсе?",
    ),
    ("dialog.confirm.title", "Подтверждение"),
    ("dialog.field.name_optional", "Имя (необязательно)"),
    ("dialog.field.path", "Путь"),
    (
        "dialog.field.startup_command",
        "При восстановлении или перезапуске",
    ),
    (
        "dialog.field.startup_command_delay",
        "Задержка перед запуском (мс)",
    ),
    ("dialog.field.title", "Заголовок"),
    (
        "dialog.hint",
        "Tab/↑↓ — переключить поле · Enter — сохранить · Esc — отмена",
    ),
    ("dialog.new_workspace.title", "Новый воркспейс"),
    ("dialog.rename_pane.title", "Переименовать панель"),
    ("dialog.rename_tab.title", "Переименовать вкладку"),
    ("dialog.rename_workspace.title", "Переименовать воркспейс"),
    (
        "dialog.startup_command.placeholder",
        "например: npm run dev",
    ),
    ("dialog.startup_command.title", "Команда запуска"),
    ("error.already_attached", "Уже подключён другой клиент"),
    ("error.config_save_failed", "Не удалось сохранить настройки"),
    ("error.fatal", "Ошибка сервера"),
    (
        "error.id_exhausted",
        "Идентификаторы закончились. Перезапустите сервер для восстановления.",
    ),
    (
        "error.input_too_large",
        "Сообщение превышает 1 МиБ. Ввод не отправлен.",
    ),
    (
        "error.last_pane",
        "Должна остаться хотя бы одна обычная панель",
    ),
    ("error.last_tab", "Нельзя закрыть последнюю вкладку"),
    ("error.name_empty", "Имя не может быть пустым"),
    ("error.name_required", "Укажите имя"),
    (
        "error.pane_limit",
        "Достигнут лимит панелей ({limit} на вкладку)",
    ),
    ("error.pane_not_found", "Панель не найдена"),
    ("error.path_not_dir", "Путь не является каталогом"),
    ("error.path_not_found", "Путь не найден"),
    ("error.path_required", "Укажите путь"),
    (
        "error.protocol_mismatch",
        "Несовместимая версия протокола; перезапустите сервер",
    ),
    ("error.spawn_failed", "Не удалось запустить оболочку"),
    (
        "error.split_no_space",
        "Нельзя разделить панель: недостаточно места",
    ),
    (
        "error.startup_command_control",
        "Команда должна быть одной строкой без управляющих символов",
    ),
    (
        "error.startup_command_delay",
        "Задержка должна быть от 0 до 60000 мс",
    ),
    (
        "error.startup_command_too_long",
        "Слишком длинная команда (максимум {limit} байт)",
    ),
    ("error.state_save_failed", "Не удалось сохранить состояние"),
    ("error.tab_not_found", "Вкладка не найдена"),
    ("error.workspace_not_found", "Воркспейс не найден"),
    (
        "help.guide.dialogs",
        "Enter сохраняет диалог, Esc отменяет его, а клик по затемнённой области за пределами диалога закрывает его. Tab или стрелки переключают поля; Space или Alt+Down открывает список, Enter или Space выбирает пункт, Esc закрывает список. В настройках над футером показано описание активного параметра; сохранение сразу применяет изменения. Текстовые поля поддерживают выделение Shift+стрелки, Ctrl+A, копирование/вырезание/вставку Ctrl+C/X/V, отмену/повтор Ctrl+Z/Ctrl+Y и перемещение по словам Ctrl+стрелки.",
    ),
    (
        "help.guide.floating",
        "Плавающие панели находятся поверх сетки и сохраняют оболочку при возврате в тайлинг. Тяните заголовок для перемещения и любую рамку или угол для изменения размера; удерживайте Ctrl при перетаскивании заголовка и отпустите на подсвеченной грани или панели, чтобы закрепить панель. Сверните её в чип в нижней строке и нажмите на чип для восстановления. Последнюю обычную панель нельзя сделать плавающей.",
    ),
    (
        "help.guide.general",
        "fram — терминальный мультиплексор: фоновый сервер держит оболочки и раскладку, пока клиент подключён. Большинство команд начинаются с префикса (по умолчанию Ctrl+b): нажмите его, затем клавишу команды. Дважды — отправить префикс в терминал, Esc — отменить. Настройки открываются из любого контекстного меню или сочетанием ниже.",
    ),
    (
        "help.guide.menus",
        "Правый клик по панели, вкладке, воркспейсу или пустому месту открывает контекстное меню. Перемещайтесь стрелками и запускайте пункт через Enter или Space. Удерживайте Ctrl при выборе «Выйти», чтобы остановить сервер вместо отсоединения, и при перезапуске оболочки, чтобы пропустить её команду запуска.",
    ),
    (
        "help.guide.mouse",
        "Клик по панели фокусирует её, а клик по вкладке или воркспейсу выбирает их. Колесо мыши прокручивает историю панели, перетаскивание внутри панели выделяет текст. При включённом автофокусе наведение курсора на панель фокусирует её. Удерживайте Alt, чтобы обойти захват мыши приложением; правый клик открывает меню fram или передаётся приложению, если оно захватило мышь.",
    ),
    (
        "help.guide.panes",
        "Панели делят вкладку на изменяемую сетку. Разделите вправо или вниз, переключайте фокус стрелками и тяните общие границы для изменения размера. Потяните заголовок панели, чтобы отделить её в плавающую; двойной клик по заголовку включает зум. Правый клик по рамке панели открывает меню: переименовать, команда запуска, перезапуск, зум, плавающая или закрыть.",
    ),
    (
        "help.guide.tabs",
        "У каждого воркспейса есть вкладки в строке над панелями. Создайте вкладку кнопкой + или сочетанием ниже, переключайтесь через [ и ] либо 1–9. Правый клик по вкладке открывает переименование, перемещение, перезапуск и закрытие; вкладки можно перетаскивать, закрывать крестиком или средним кликом. Последнюю вкладку воркспейса закрыть нельзя.",
    ),
    (
        "help.guide.workspaces",
        "В левой боковой панели перечислены воркспейсы (папки проектов). Через её контекстное меню можно добавить, переименовать, удалить воркспейс или остановить все его сессии. Перетаскивайте пункты для изменения порядка, тяните границу панели для изменения ширины или сворачивания, а стрелкой у строки вкладок разверните её обратно. Пульсирующая точка отмечает воркспейсы с запущенными оболочками.",
    ),
    ("help.section.dialogs", "Диалоги и настройки"),
    ("help.section.floating", "Плавающие панели"),
    ("help.section.general", "Начало работы"),
    ("help.section.menus", "Меню"),
    ("help.section.mouse", "Мышь"),
    ("help.section.panes", "Панели и разделение"),
    ("help.section.tabs", "Вкладки"),
    ("help.section.workspaces", "Воркспейсы"),
    ("help.tab.dialogs", "Диалоги"),
    ("help.tab.general", "Основное"),
    ("help.tab.menus", "Меню"),
    ("help.tab.mouse", "Мышь"),
    ("help.tab.panes", "Панели"),
    ("help.tab.tabs", "Вкладки"),
    ("help.tab.workspaces", "Воркспейсы"),
    ("help.title", "Справка"),
    ("hint.confirm.choose", "Выбрать"),
    ("hint.confirm.confirm", "Подтвердить"),
    ("hint.dialog.cancel", "Отмена"),
    ("hint.dialog.field", "Поле"),
    ("hint.dialog.open_list", "Список"),
    ("hint.dialog.save", "Сохранить / ОК"),
    ("hint.dropdown.choose", "Выбрать"),
    ("hint.dropdown.close", "Закрыть"),
    ("hint.dropdown.confirm", "Подтвердить"),
    ("hint.help.close", "Закрыть"),
    ("hint.help.prefix_cancel", "Отменить префикс"),
    ("hint.help.prefix_literal", "Отправить префикс в терминал"),
    ("hint.help.scroll", "Прокрутка"),
    ("hint.help.tabs", "Сменить вкладку"),
    ("hint.menu.close", "Закрыть"),
    ("hint.menu.run", "Выполнить"),
    ("hint.menu.select", "Выбор"),
    ("hint.pane.close", "Закрыть панель"),
    ("hint.pane.detach", "Отсоединить"),
    ("hint.pane.float", "Плавающая / вернуть"),
    ("hint.pane.focus", "Фокус панели"),
    ("hint.pane.minimize", "Свернуть плавающую"),
    ("hint.pane.new_tab", "Новая вкладка"),
    ("hint.pane.settings", "Настройки"),
    ("hint.pane.split_down", "Разделить вниз"),
    ("hint.pane.split_right", "Разделить вправо"),
    ("hint.pane.switch_tab", "Переключить вкладку"),
    ("hint.pane.zoom", "Зумировать панель"),
    ("hint.settings.list", "Список"),
    ("hint.settings.save", "Сохранить"),
    ("hint.sidebar.new_tab", "Новая вкладка"),
    ("hint.sidebar.new_workspace", "Новый воркспейс"),
    ("hint.sidebar.settings", "Настройки"),
    ("hint.tabbar.new_floating", "Новая плавающая панель"),
    ("hint.tabbar.new_tab", "Новая вкладка"),
    ("hint.tabbar.select", "Выбрать вкладку"),
    ("hint.tabbar.settings", "Настройки"),
    ("hint.tabbar.switch", "Пред. / след. вкладка"),
    ("hint.workspace.new_tab", "Новая вкладка"),
    ("hint.workspace.new_workspace", "Новый воркспейс"),
    ("hint.workspace.settings", "Настройки"),
    ("menu.control_click_hint", "Ctrl+Click"),
    ("menu.empty.new_floating", "Новая плавающая панель"),
    ("menu.empty.new_split_down", "Новая панель: разделить вниз"),
    (
        "menu.empty.new_split_right",
        "Новая панель: разделить вправо",
    ),
    ("menu.exit", "Выйти"),
    ("menu.exit_stop_server", "Выйти и остановить сервер"),
    ("menu.pane.close", "Закрыть панель"),
    ("menu.pane.make_floating", "Сделать плавающей"),
    ("menu.pane.minimize", "Свернуть"),
    ("menu.pane.rename", "Переименовать…"),
    ("menu.pane.restart_shell", "Перезапустить оболочку"),
    (
        "menu.pane.restart_shell_without_command",
        "Перезапустить оболочку без команды",
    ),
    ("menu.pane.restore", "Восстановить"),
    ("menu.pane.set_startup_command", "Задать команду запуска…"),
    ("menu.pane.split_down", "Разделить вниз"),
    ("menu.pane.split_right", "Разделить вправо"),
    ("menu.pane.tile_back", "Вернуть в тайлинг"),
    ("menu.pane.unzoom", "Выйти из зума"),
    ("menu.pane.zoom", "Зумировать панель"),
    ("menu.settings", "Настройки"),
    ("menu.sidebar.add", "Добавить воркспейс…"),
    ("menu.sidebar.move_down", "Переместить вниз"),
    ("menu.sidebar.move_up", "Переместить вверх"),
    ("menu.sidebar.remove", "Удалить воркспейс"),
    ("menu.sidebar.rename", "Переименовать воркспейс…"),
    ("menu.sidebar.stop_sessions", "Остановить все сессии"),
    ("menu.tab.close", "Закрыть вкладку"),
    ("menu.tab.move_left", "Переместить влево"),
    ("menu.tab.move_right", "Переместить вправо"),
    ("menu.tab.rename", "Переименовать вкладку…"),
    ("menu.tab.restart_all", "Перезапустить все"),
    (
        "menu.tab.restart_all_without_command",
        "Перезапустить все без команды",
    ),
    ("menu.tabs.new_floating", "Новая плавающая панель"),
    ("menu.tabs.new_tab", "Новая вкладка"),
    ("menu.title.floating", "Плавающая панель"),
    ("menu.title.pane", "Панель"),
    ("menu.title.tab", "Вкладка"),
    ("menu.title.tabs", "Вкладки"),
    ("menu.title.workspace", "Рабочая область"),
    ("menu.title.workspace_item", "Воркспейс"),
    ("menu.title.workspaces", "Воркспейсы"),
    ("pane.default_title", "Оболочка"),
    ("pane.exited", "(завершено)"),
    ("pane.zoomed_badge", " ЗУМ "),
    ("prefix.unknown", "Неизвестная команда префикса"),
    ("settings.accent_color", "Акцентный цвет"),
    ("settings.auto_focus", "Автофокус при наведении"),
    ("settings.border_color", "Цвет границы"),
    ("settings.border_style", "Стиль границ"),
    ("settings.color_black", "Чёрный"),
    ("settings.color_blue", "Синий"),
    ("settings.color_cyan", "Голубой"),
    ("settings.color_darkgray", "Тёмно-серый"),
    ("settings.color_gray", "Серый"),
    ("settings.color_green", "Зелёный"),
    ("settings.color_lightblue", "Светло-синий"),
    ("settings.color_lightcyan", "Светло-голубой"),
    ("settings.color_lightgreen", "Светло-зелёный"),
    ("settings.color_lightmagenta", "Светло-пурпурный"),
    ("settings.color_lightred", "Светло-красный"),
    ("settings.color_lightyellow", "Светло-жёлтый"),
    ("settings.color_magenta", "Пурпурный"),
    ("settings.color_red", "Красный"),
    ("settings.color_white", "Белый"),
    ("settings.color_yellow", "Жёлтый"),
    ("settings.cursor_style", "Форма курсора"),
    ("settings.default_shell", "Оболочка по умолчанию"),
    (
        "settings.desc.accent_color",
        "Акцентный цвет фокуса панели, активной вкладки, выбора и подсветки.",
    ),
    (
        "settings.desc.auto_focus",
        "Автоматически фокусировать панель при наведении курсора мыши.",
    ),
    (
        "settings.desc.border_color",
        "Базовый цвет рамок панелей, вкладок, меню и диалогов.",
    ),
    (
        "settings.desc.border_style",
        "Форма углов рамок панелей, диалогов, меню и других блоков.",
    ),
    (
        "settings.desc.cursor_style",
        "Форма и мигание курсора терминала.",
    ),
    (
        "settings.desc.default_shell",
        "Оболочка для новых панелей, если не задана команда запуска.",
    ),
    (
        "settings.desc.floating_height",
        "Фиксированная высота плавающих панелей в ячейках; пусто или 0 — автоматически.",
    ),
    (
        "settings.desc.floating_width",
        "Фиксированная ширина плавающих панелей в ячейках; пусто или 0 — автоматически.",
    ),
    (
        "settings.desc.language",
        "Язык интерфейса; применяется после сохранения настроек.",
    ),
    (
        "settings.desc.min_pane_height",
        "Минимальная высота панели в ячейках (включая рамку).",
    ),
    (
        "settings.desc.min_pane_width",
        "Минимальная ширина панели в ячейках (включая рамку).",
    ),
    (
        "settings.desc.on_close",
        "Что делать с сервером при закрытии клиента: «Отсоединить» оставит панели работать, «Завершить сервер» остановит его.",
    ),
    (
        "settings.desc.prefix",
        "Сочетание, открывающее команды fram, например C-b. Нажмите дважды, чтобы отправить его в терминал.",
    ),
    (
        "settings.desc.show_paths",
        "Показывать путь к каталогу воркспейса в боковой панели.",
    ),
    (
        "settings.desc.sidebar_width",
        "Ширина боковой панели воркспейсов в ячейках.",
    ),
    (
        "settings.desc.text_color",
        "Базовый цвет текста; остальные цвета интерфейса выводятся из него.",
    ),
    (
        "settings.desc.translate_hotkeys",
        "Переводить сочетания в русской раскладке (Ctrl+ч) в латинские клавиши (Ctrl+x).",
    ),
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
    ("settings.floating_height", "Высота плавающего окна"),
    ("settings.floating_unset", "выкл"),
    ("settings.floating_width", "Ширина плавающего окна"),
    ("settings.language", "Язык интерфейса"),
    ("settings.min_pane_height", "Мин. высота панели"),
    ("settings.min_pane_width", "Мин. ширина панели"),
    ("settings.on_close", "При закрытии"),
    ("settings.prefix", "Префиксная клавиша"),
    ("settings.show_paths", "Показывать пути"),
    ("settings.sidebar_width", "Ширина сайдбара"),
    ("settings.text_color", "Цвет текста"),
    ("settings.title", "Настройки"),
    ("settings.translate_hotkeys", "Перевод команд RU в EN"),
    ("settings.value_border_rounded", "Скруглённые"),
    ("settings.value_border_square", "Прямые"),
    ("settings.value_cursor_beam", "Линия"),
    ("settings.value_cursor_beam_blink", "Мигающая линия"),
    ("settings.value_cursor_block", "Блок"),
    ("settings.value_cursor_block_blink", "Мигающий блок"),
    ("settings.value_cursor_underline", "Подчёркивание"),
    (
        "settings.value_cursor_underline_blink",
        "Мигающее подчёркивание",
    ),
    ("settings.value_detach", "Отсоединить"),
    ("settings.value_en", "English"),
    ("settings.value_no", "Нет"),
    ("settings.value_quit", "Завершить сервер"),
    ("settings.value_ru", "Русский"),
    ("settings.value_yes", "Да"),
    ("tab.default_title", "Вкладка"),
    ("toast.config_saved", "Настройки сохранены"),
    ("toast.config_warning", "Конфигурация исправлена"),
    ("toast.pane_exited", "Оболочка завершена"),
    (
        "toast.pty_closed",
        "Ввод в терминал закрыт. Данные не отправлены.",
    ),
    (
        "toast.pty_full",
        "Очередь терминала заполнена. Проверьте последний ввод.",
    ),
    ("toast.pty_write_failed", "Ошибка записи в терминал"),
    ("toast.resize_failed", "Ошибка изменения размера терминала"),
    (
        "toast.startup_rejected",
        "Не удалось поставить стартовую команду в очередь.",
    ),
    (
        "toast.state_read_only",
        "Не удалось безопасно восстановить состояние. Изменения раскладки не сохранятся.",
    ),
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
    fn startup_command_keys_are_translated() {
        let keys = [
            (
                "dialog.field.startup_command",
                "Runs on restore or restart",
                "При восстановлении или перезапуске",
            ),
            (
                "dialog.field.startup_command_delay",
                "Delay before running (ms)",
                "Задержка перед запуском (мс)",
            ),
            (
                "dialog.startup_command.placeholder",
                "e.g. npm run dev",
                "например: npm run dev",
            ),
            (
                "dialog.startup_command.title",
                "Startup command",
                "Команда запуска",
            ),
            (
                "error.startup_command_control",
                "Command must be a single line without control characters",
                "Команда должна быть одной строкой без управляющих символов",
            ),
            (
                "error.startup_command_delay",
                "Delay must be from 0 to 60000 milliseconds",
                "Задержка должна быть от 0 до 60000 мс",
            ),
            (
                "error.startup_command_too_long",
                "Command is too long (maximum {limit} bytes)",
                "Слишком длинная команда (максимум {limit} байт)",
            ),
            (
                "menu.pane.restart_shell",
                "Restart shell",
                "Перезапустить оболочку",
            ),
            (
                "menu.pane.set_startup_command",
                "Set startup command…",
                "Задать команду запуска…",
            ),
            (
                "hint.pane.minimize",
                "Minimize floating",
                "Свернуть плавающую",
            ),
        ];
        for (key, en, ru) in keys {
            assert_eq!(t(Lang::En, key), en, "{key}");
            assert_eq!(t(Lang::Ru, key), ru, "{key}");
        }
    }

    #[test]
    fn confirmation_keys_are_translated() {
        let keys = [
            ("dialog.button.no", "No", "Нет"),
            ("dialog.button.yes", "Yes", "Да"),
            ("dialog.confirm.title", "Confirmation", "Подтверждение"),
            (
                "dialog.confirm.close_pane",
                "Are you sure you want to close this pane?",
                "Вы действительно хотите удалить панель?",
            ),
            (
                "dialog.confirm.close_tab",
                "Are you sure you want to close this tab?",
                "Вы действительно хотите удалить вкладку?",
            ),
            (
                "dialog.confirm.remove_workspace",
                "Are you sure you want to remove this workspace?",
                "Вы действительно хотите удалить воркспейс?",
            ),
            (
                "dialog.confirm.stop_workspace_sessions",
                "Are you sure you want to stop all sessions in this workspace?",
                "Вы действительно хотите остановить все сессии в этом воркспейсе?",
            ),
            ("hint.confirm.choose", "Choose", "Выбрать"),
            ("hint.confirm.confirm", "Confirm", "Подтвердить"),
        ];
        for (key, en, ru) in keys {
            assert_eq!(t(Lang::En, key), en, "{key}");
            assert_eq!(t(Lang::Ru, key), ru, "{key}");
        }
    }

    #[test]
    fn workspace_session_keys_are_translated() {
        assert_eq!(
            t(Lang::En, "menu.sidebar.stop_sessions"),
            "Stop all sessions"
        );
        assert_eq!(
            t(Lang::Ru, "menu.sidebar.stop_sessions"),
            "Остановить все сессии"
        );
        assert_eq!(
            t(Lang::En, "dialog.confirm.stop_workspace_sessions"),
            "Are you sure you want to stop all sessions in this workspace?"
        );
        assert_eq!(
            t(Lang::Ru, "dialog.confirm.stop_workspace_sessions"),
            "Вы действительно хотите остановить все сессии в этом воркспейсе?"
        );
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
