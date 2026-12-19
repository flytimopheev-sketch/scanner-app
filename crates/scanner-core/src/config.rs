//! Пути к данным приложения (XDG Base Directory).

use std::path::PathBuf;

fn home() -> PathBuf {
    std::env::var("HOME").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("/tmp"))
}

fn xdg_dir(var: &str, default: &str) -> PathBuf {
    std::env::var(var).map(PathBuf::from).unwrap_or_else(|_| home().join(default))
}

/// Каталог данных: `$XDG_DATA_HOME/scanner-app` (`~/.local/share/scanner-app`).
pub fn data_dir() -> PathBuf {
    let dir = xdg_dir("XDG_DATA_HOME", ".local/share").join("scanner-app");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Каталог конфигурации: `$XDG_CONFIG_HOME/scanner-app`.
pub fn config_dir() -> PathBuf {
    let dir = xdg_dir("XDG_CONFIG_HOME", ".config").join("scanner-app");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Путь к базе SQLite (устройства, профили, настройки).
pub fn db_path() -> PathBuf {
    data_dir().join("scanner-app.db")
}

/// Временный каталог для отсканированных страниц.
pub fn tmp_scan_dir() -> PathBuf {
    let dir = data_dir().join("tmp").join("scans");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Каталог журналов.
pub fn logs_dir() -> PathBuf {
    let dir = data_dir().join("logs");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Путь к журналу ошибок GUI.
pub fn gui_log_path() -> PathBuf {
    logs_dir().join("gui.log")
}

/// Простое добавление строки в журнал ошибок с меткой времени.
pub fn append_log(msg: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(gui_log_path()) {
        let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
        let _ = writeln!(f, "[{ts}] {msg}");
    }
}

/// Очистка старых временных сканов: каталоги job-*/preview-*/send-*/cli-*/
/// sane-cfg-* и файлы кэша edit-* старше max_age. Вызывается при старте GUI;
/// порог по времени не трогает файлы возможного второго экземпляра приложения.
pub fn cleanup_tmp(max_age: std::time::Duration) {
    let dir = tmp_scan_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else { return };
    let now = std::time::SystemTime::now();
    for e in entries.filter_map(|e| e.ok()) {
        let name = e.file_name();
        let name = name.to_string_lossy();
        let is_tmp = name.starts_with("job-")
            || name.starts_with("preview-")
            || name.starts_with("send-")
            || name.starts_with("cli-")
            || name.starts_with("sane-cfg-")
            || name.starts_with("edit-");
        if !is_tmp {
            continue;
        }
        let Ok(md) = e.metadata() else { continue };
        let Ok(modified) = md.modified() else { continue };
        let old = now.duration_since(modified).map(|d| d > max_age).unwrap_or(false);
        if !old {
            continue;
        }
        let p = e.path();
        if p.is_dir() {
            let _ = std::fs::remove_dir_all(&p);
        } else {
            let _ = std::fs::remove_file(&p);
        }
    }
}
