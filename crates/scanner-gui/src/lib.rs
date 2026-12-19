//! Библиотечная часть GUI. Модули вынесены в lib, чтобы интеграционные
//! тесты могли проверять логику (клиент воркера, состояние) без запуска
//! окна; бинарная обвязка — в main.rs.

#![allow(deprecated)] // FileChooserDialog — совместимость с GTK 4.6 (РЕД ОС)

pub mod app;
pub mod icons;
pub mod shots;
pub mod state;
pub mod ui;
pub mod worker;
