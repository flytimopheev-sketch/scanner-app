//! Регрессия «выбираешь любой другой сканер — вся программа зависает».
//!
//! Раньше все долгие операции воркера (list/capabilities/scan/preview)
//! сериализовались общим op_lock: проба недоступного сетевого устройства
//! занимала до 30 с и блокировала ВСЕ остальные операции — переключение
//! сканеров выглядело как зависание приложения. Теперь проба и поиск
//! устройств идут в собственных процессах, не касаются общего
//! child/cancel и выполняются параллельно.
//!
//! Тест использует фальшивый scanimage (SCANIMAGE_BIN):
//! * `test:OK` — отвечает мгновенно корректным выводом --help;
//! * `airscan:Dead` — «висит» 5 с и завершается ошибкой Invalid argument
//!   (как недоступный airscan-сканер на РЕД ОС).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use scanner_core::scanimage::ScanimageBackend;
use scanner_core::ScannerBackend;

const DEAD_WAIT_SECS: u64 = 5;

fn fake_scanimage() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "scanner-caps-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("fake-scanimage");
    let body = format!(
        r#"#!/bin/sh
joined="$*"
case "$joined" in
  *"-L"*)
    printf "device \`test:OK' is a Fake Test flatbed scanner\n"
    printf "device \`airscan:Dead' is a Fake Dead network scanner\n"
    exit 0
    ;;
  *"--help -d airscan:Dead"*)
    # Имитация недоступного сетевого устройства: открытие висит,
    # затем SANE отдаёт Invalid argument.
    sleep {DEAD_WAIT_SECS}
    echo "scanimage: open of device 'airscan:Dead' failed: Invalid argument" >&2
    exit 1
    ;;
  *"--help -d test:OK"*)
    cat <<'EOF'
Usage: scanimage [OPTION]...

Options specific to device `test:OK':
  --resolution 75|150|300|600dpi [150]
    Sets the resolution of the scanned image.
  --mode Color|Gray|Lineart [Color]
    Selects the scan mode (e.g., lineart, monochrome, or color).
  --source Flatbed|ADF [Flatbed]
    Selects the scan source.
EOF
    exit 0
    ;;
  *)
    echo "fake-scanimage: unexpected args: $joined" >&2
    exit 9
    ;;
esac
"#
    );
    std::fs::write(&script, body).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    script
}

/// Три параллельные пробы недоступного устройства завершаются вместе,
/// а не по очереди: если бы пробы сериализовались (как раньше под
/// op_lock), суммарное время было бы >= 3 x DEAD_WAIT.
#[test]
fn dead_device_probes_run_in_parallel() {
    let script = fake_scanimage();
    // SAFETY (edition 2021): единственный тест в бинарнике, гонок по env нет.
    std::env::set_var("SCANIMAGE_BIN", &script);

    let backend = Arc::new(ScanimageBackend::new());
    let start = Instant::now();
    let mut handles = Vec::new();
    for _ in 0..3 {
        let b = backend.clone();
        handles.push(std::thread::spawn(move || {
            let r = b.capabilities("airscan:Dead");
            (Instant::now(), r)
        }));
    }
    let mut errors = Vec::new();
    for h in handles {
        let (at, r) = h.join().unwrap();
        let e = r.expect_err("недоступное устройство обязано дать ошибку");
        assert!(at - start < Duration::from_secs(DEAD_WAIT_SECS + 4));
        errors.push(e.to_string());
    }
    let total = start.elapsed();
    assert!(
        total < Duration::from_secs(3 * DEAD_WAIT_SECS),
        "пробы сериализовались: {:?} (ожидалось < {} с параллельно)",
        total,
        3 * DEAD_WAIT_SECS
    );
    for e in &errors {
        assert!(
            e.contains("Invalid argument"),
            "текст ошибки потерял причину SANE: {e}"
        );
    }
    println!("3 параллельные пробы за {total:?}: ок");
    let _ = std::fs::remove_dir_all(script.parent().unwrap());
}

/// Поиск устройств не ждёт завершения зависшей пробы: раньше -L стоял
/// в очереди за пробой (op_lock) и «обновить список» подвисало на
/// десятки секунд.
#[test]
fn list_devices_not_blocked_by_stuck_probe() {
    let script = fake_scanimage();
    std::env::set_var("SCANIMAGE_BIN", &script);

    let backend = Arc::new(ScanimageBackend::new());

    // Запускаем зависающую пробу в фоне.
    {
        let b = backend.clone();
        std::thread::spawn(move || {
            let _ = b.capabilities("airscan:Dead");
        });
    }
    // Даём пробе захватить ресурсы (в старом коде — op_lock).
    std::thread::sleep(Duration::from_millis(300));

    let start = Instant::now();
    let devices = backend.list_devices().expect("поиск устройств не должен падать");
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(DEAD_WAIT_SECS),
        "поиск устройств ждал зависшую пробу: {:?}",
        elapsed
    );
    assert_eq!(devices.len(), 2, "ожидались оба фейковых устройства");
    assert_eq!(devices[0].device_name, "test:OK");
    assert_eq!(devices[1].device_name, "airscan:Dead");
    println!("поиск устройств за {elapsed:?} при зависшей пробе: ок");
    let _ = std::fs::remove_dir_all(script.parent().unwrap());
}

/// Рабочее устройство пробуется успешно параллельно с зависшей пробой.
#[test]
fn healthy_device_probe_not_blocked_by_stuck_probe() {
    let script = fake_scanimage();
    std::env::set_var("SCANIMAGE_BIN", &script);

    let backend = Arc::new(ScanimageBackend::new());
    {
        let b = backend.clone();
        std::thread::spawn(move || {
            let _ = b.capabilities("airscan:Dead");
        });
    }
    std::thread::sleep(Duration::from_millis(300));

    let start = Instant::now();
    let caps = backend
        .capabilities("test:OK")
        .expect("рабочее устройство должно пробоваться при зависшей соседней пробе");
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(DEAD_WAIT_SECS),
        "проба рабочего устройства ждала зависшую: {:?}",
        elapsed
    );
    assert!(caps.modes.contains(&scanner_core::ScanMode::Color));
    assert_eq!(caps.resolutions, vec![75, 150, 300, 600]);
    println!("проба рабочего устройства за {elapsed:?}: ок");
    let _ = std::fs::remove_dir_all(script.parent().unwrap());
}
