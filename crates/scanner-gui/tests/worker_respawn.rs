//! Интеграционный тест: смерть воркера не должна ломать GUI-клиент.
//!
//! Сценарий воспроизводит баг РЕД ОС «при перевыборе сканера программа
//! зависает»: воркер погибает, пока Capabilities-запрос в полёте. Клиент
//! обязан (1) сообщить о смерти (Dead), (2) лениво перезапустить процесс
//! по следующему запросу, (3) доставить запрос заново и получить ответ.
//! До фикса второй request() молча терялся — интерфейс оставался в
//! состоянии «Проверка сканера…» навсегда.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use scanner_gui::worker::{WorkerClient, WorkerIn};

/// Убить все процессы scanner-worker (запущены клиентом в этом тесте).
fn kill_worker_processes() {
    let my_pid = std::process::id();
    let mut killed = 0;
    if let Ok(entries) = std::fs::read_dir("/proc") {
        for e in entries.flatten() {
            let Ok(cmd) = std::fs::read_to_string(e.path().join("cmdline")) else { continue };
            if cmd.contains("scanner-worker") {
                let pid: u32 = match e.file_name().to_string_lossy().parse() {
                    Ok(p) => p,
                    Err(_) => continue,
                };
                if pid == my_pid {
                    continue;
                }
                kill9(pid);
                killed += 1;
            }
        }
    }
    assert!(killed >= 1, "не нашли процесс scanner-worker для убийства");
}

/// kill(pid, SIGKILL) без внешних крейтов.
fn kill9(pid: u32) {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    unsafe {
        kill(pid as i32, 9);
    }
}

#[test]
fn worker_respawn_after_death() {
    // Фальшивый scanimage: любая операция спит 3 с и завершается ошибкой —
    // Capabilities висит достаточно долго, чтобы воркера можно было убить.
    let tmp = std::env::temp_dir().join(format!("scanner-test-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let fake = tmp.join("scanimage");
    std::fs::write(&fake, "#!/bin/sh\nsleep 3\nexit 1\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    // Воркер ищется рядом с текущим exe либо в PATH — подсовываем target/debug.
    let target_debug = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/debug")
        .canonicalize()
        .unwrap();
    let path = std::env::var("PATH").unwrap_or_default();
    std::env::set_var("PATH", format!("{}:{}", target_debug.display(), path));
    std::env::set_var("SCANIMAGE_BIN", &fake);
    std::env::set_var("SCANNER_BACKEND", "scanimage");

    // Точная реплика реального GUI: MainLoop на контексте по умолчанию.
    let mc = gtk4::glib::MainContext::default();
    let ml = gtk4::glib::MainLoop::new(Some(&mc), false);

    let msgs: Arc<Mutex<Vec<WorkerIn>>> = Arc::new(Mutex::new(Vec::new()));
    let dead_seen = Arc::new(AtomicBool::new(false));

    let client = WorkerClient::spawn({
        let msgs = msgs.clone();
        let dead_seen = dead_seen.clone();
        move |m| {
            if let WorkerIn::Dead(_) = &m {
                dead_seen.store(true, Ordering::SeqCst);
            }
            msgs.lock().unwrap().push(m);
        }
    })
    .expect("воркер должен запускаться");
    assert!(client.is_alive(), "воркер должен быть жив после запуска");

    // 1) Capabilities в полёте.
    let _id1 = client
        .request(scanner_core::Request::Capabilities {
            device: "test:slow".into(),
        })
        .expect("первый запрос должен быть доставлен");

    // 2) Через 300 мс убиваем воркера (запрос ещё в полёте — fake спит 3 с).
    {
        gtk4::glib::timeout_add_local(Duration::from_millis(300), move || {
            kill_worker_processes();
            gtk4::glib::ControlFlow::Break
        });
    }

    // 3) Штатный конечный автомат в главном цикле (как в реальном GUI):
    //    после Dead повторяем запрос — ленивый перезапуск внутри request();
    //    после ответа на него — выходим. Предохранитель — 30 с.
    let second_sent = Arc::new(AtomicBool::new(false));
    let got_resp2 = Arc::new(AtomicBool::new(false));
    {
        let msgs = msgs.clone();
        let dead_seen = dead_seen.clone();
        let second_sent = second_sent.clone();
        let got_resp2 = got_resp2.clone();
        let client = client.clone();
        let ml = ml.clone();
        gtk4::glib::timeout_add_local(Duration::from_millis(50), move || {
            if dead_seen.load(Ordering::SeqCst) && !second_sent.load(Ordering::SeqCst) {
                // Перевыбор сканера после смерти воркера: запрос обязан быть
                // доставлен заново (ленивый respawn), а не потерян молча.
                let id2 = client.request(scanner_core::Request::Capabilities {
                    device: "test:slow2".into(),
                });
                assert!(
                    id2.is_some(),
                    "после смерти воркера запрос должен доставляться (respawn)"
                );
                assert!(client.is_alive());
                second_sent.store(true, Ordering::SeqCst);
            }
            if !got_resp2.load(Ordering::SeqCst) {
                let has_err = msgs.lock().unwrap().iter().any(|m| matches!(m, WorkerIn::Err { .. }));
                if has_err {
                    got_resp2.store(true, Ordering::SeqCst);
                }
            }
            if got_resp2.load(Ordering::SeqCst) {
                ml.quit();
                return gtk4::glib::ControlFlow::Break;
            }
            gtk4::glib::ControlFlow::Continue
        });
    }
    {
        let ml = ml.clone();
        gtk4::glib::timeout_add_local(Duration::from_secs(30), move || {
            ml.quit();
            gtk4::glib::ControlFlow::Break
        });
    }

    ml.run();

    assert!(dead_seen.load(Ordering::SeqCst), "не получили Dead после убийства воркера");
    assert!(second_sent.load(Ordering::SeqCst), "повторный запрос не был отправлен");
    assert!(
        got_resp2.load(Ordering::SeqCst),
        "ответ на повторный запрос не пришёл — воркер не перезапустился"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}
