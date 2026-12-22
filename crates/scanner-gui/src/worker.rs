//! Клиент воркера: отдельный процесс scanner-worker, JSON-lines поверх
//! stdin/stdout. Ответы доставляются в главный цикл GTK через async-channel.
//!
//! Воркер может умереть в любой момент (сбой, OOM, kill): клиент это
//! замечает (поток-читатель получает EOF), помечает процесс мёртвым и
//! ЛЕНИВО перезапускает его по первому новому запросу. Приложение при
//! этом не перезапускается и не зависает: каждый запрос либо доставлен
//! (возвращён id), либо честно отклонён (возвращён None — вызывающая
//! сторона обязана сбросить ожидания и показать ошибку).

use std::cell::{Cell, RefCell};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use scanner_core::scan_job::{Request, Response, WorkerRequest};
use scanner_core::ScanEvent;
use gtk4::glib;

/// Минимальная пауза между перезапусками воркера (анти-шторм).
const RESTART_COOLDOWN: Duration = Duration::from_secs(2);

/// Сообщение от воркера в UI.
#[derive(Debug, Clone)]
pub enum WorkerIn {
    Ok { id: u64, result: serde_json::Value },
    Err { id: u64, code: String, message: String },
    Event(ScanEvent),
    /// Воркер завершился / не отвечает / не смог запуститься.
    Dead(String),
}

type OnMsg = Rc<dyn Fn(WorkerIn)>;

/// Текущий экземпляр дочернего процесса. Пересоздаётся при перезапуске.
/// Сам Child принадлежит потоку-читателю: на EOF он пожимает процесс
/// (wait) и помечает клиента мёртвым.
struct WorkerInner {
    req_tx: async_channel::Sender<(u64, Request)>,
}

pub struct WorkerClient {
    counter: Cell<u64>,
    on_msg: OnMsg,
    /// Жив ли текущий child. Читается из потока-читателя, поэтому atomic.
    alive: Arc<AtomicBool>,
    /// Канал запросов текущего экземпляра. None = воркер не запущен.
    inner: RefCell<Option<WorkerInner>>,
    /// Время последнего перезапуска (анти-шторм).
    last_restart: Cell<Option<Instant>>,
}

impl WorkerClient {
    /// Запустить воркера и мост в главный цикл GTK.
    /// Ошибка запуска воркера НЕ роняет приложение: она доставляется
    /// в UI как WorkerIn::Dead с понятным сообщением, а повторные
    /// запросы будут лениво перезапускать процесс.
    pub fn spawn(on_msg: impl Fn(WorkerIn) + 'static) -> anyhow::Result<Rc<Self>> {
        let client = Rc::new(Self {
            counter: Cell::new(0),
            on_msg: Rc::new(on_msg),
            alive: Arc::new(AtomicBool::new(false)),
            inner: RefCell::new(None),
            last_restart: Cell::new(None),
        });
        client.start_child();
        Ok(client)
    }

    /// Путь к бинарнику воркера: рядом с GUI или в PATH.
    fn worker_bin() -> PathBuf {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("scanner-worker")))
            .filter(|p| p.exists())
            .unwrap_or_else(|| PathBuf::from("scanner-worker"))
    }

    /// Запустить дочерний процесс и его потоки. Вызывается при старте и
    /// при каждом перезапуске. Ошибка старта доставляется в UI как Dead.
    fn start_child(&self) {
        let bin = Self::worker_bin();

        // stderr воркера — в файл журнала (не в journalctl): из GUI его иначе
        // не увидеть. Журнал усечётся при следующем запуске GUI.
        let worker_log = scanner_core::config::logs_dir().join("worker.log");
        let err_file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&worker_log)
            .ok();

        let mut cmd = Command::new(&bin);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Память воркера: ограничиваем арены glibc и снаружи (на случай
            // воркера, собранного без лимита в main), freed-кадры возвращаются ОС.
            .env("MALLOC_ARENA_MAX", "2")
            // RUST_LOG=info: в worker.log попадает полный ход задания
            // (вызовы scanimage, кандидаты URI, каждая записанная страница,
            // докачки, решения «податчик пуст») — без него диагностика
            // пользовательских сценариев невозможна.
            .env("RUST_LOG", "info");
        if let Some(f) = err_file {
            cmd.stderr(Stdio::from(f));
        } else {
            cmd.stderr(Stdio::null());
        }

        let mut child: Child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let msg = format!(
                    "не удалось запустить воркера {bin:?}: {e}. / failed to spawn worker"
                );
                scanner_core::config::append_log(&msg);
                self.alive.store(false, Ordering::SeqCst);
                (self.on_msg)(WorkerIn::Dead(msg));
                return;
            }
        };

        let (req_tx, req_rx) = async_channel::unbounded::<(u64, Request)>();
        let (in_tx, in_rx) = async_channel::unbounded::<WorkerIn>();

        // Мост в главный цикл GTK: свой на каждый экземпляр процесса;
        // завершается, когда поток-читатель роняет in_tx.
        let on_msg = self.on_msg.clone();
        glib::spawn_future_local(async move {
            while let Ok(msg) = in_rx.recv().await {
                on_msg(msg);
            }
        });

        // Поток записи запросов. При смерти канала/потока stdin просто
        // выходит; запросы после этого не доставляются (send вернёт Err),
        // что для клиента означает «воркер мёртв» и ведёт к перезапуску.
        if let Some(mut stdin) = child.stdin.take() {
            std::thread::spawn(move || {
                while let Ok((id, req)) = req_rx.recv_blocking() {
                    let line = match serde_json::to_string(&WorkerRequest { id, request: req }) {
                        Ok(mut s) => {
                            s.push('\n');
                            s
                        }
                        Err(_) => break,
                    };
                    if stdin.write_all(line.as_bytes()).is_err() || stdin.flush().is_err() {
                        break;
                    }
                }
            });
        }

        // Поток чтения ответов/событий: EOF = воркер завершился. Здесь же
        // пожинаем процесс (wait), чтобы не копить зомби.
        {
            let alive = self.alive.clone();
            let err_tx = in_tx.clone();
            std::thread::spawn(move || {
                let stdout = child.stdout.take().expect("stdout piped");
                for line in BufReader::new(stdout).lines().map_while(|l| l.ok()) {
                    let Ok(resp) = serde_json::from_str::<Response>(&line) else { continue };
                    let msg = match resp {
                        Response::Ok { id, result } => WorkerIn::Ok { id, result },
                        Response::Err { id, code, message } => WorkerIn::Err { id, code, message },
                        Response::Event { event } => WorkerIn::Event(event),
                    };
                    if err_tx.send_blocking(msg).is_err() {
                        break;
                    }
                }
                alive.store(false, Ordering::SeqCst);
                let _ = child.wait();
                let _ = err_tx.send_blocking(WorkerIn::Dead("worker exited".into()));
            });
        }

        self.alive.store(true, Ordering::SeqCst);
        *self.inner.borrow_mut() = Some(WorkerInner { req_tx });
    }

    /// Жив ли воркер.
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    /// Перезапустить воркер (если он мёртв и cooldown истёк).
    /// Возвращает true, если после вызова воркер жив.
    pub fn respawn(&self) -> bool {
        if self.is_alive() {
            return true;
        }
        if let Some(t) = self.last_restart.get() {
            if t.elapsed() < RESTART_COOLDOWN {
                return false;
            }
        }
        self.last_restart.set(Some(Instant::now()));

        // Роняем старый канал запросов (writer-поток прежнего экземпляра
        // завершится); сам прежний процесс уже пожат его потоком-читателем.
        *self.inner.borrow_mut() = None;
        self.start_child();
        self.is_alive()
    }

    /// Отправить запрос, вернув id для сопоставления ответа. Если воркер
    /// мёртв — лениво перезапускаем его и повторяем отправку. Если
    /// доставить не удалось (воркер не стартует) — возвращаем None:
    /// вызывающая сторона обязана сбросить ожидание и сообщить об ошибке,
    /// иначе интерфейс «зависнет» в состоянии ожидания навсегда.
    pub fn request(&self, req: Request) -> Option<u64> {
        let id = self.counter.get() + 1;
        self.counter.set(id);

        if !self.is_alive() {
            self.respawn();
        }
        if let Some(inner) = self.inner.borrow().as_ref() {
            if inner.req_tx.send_blocking((id, req.clone())).is_ok() {
                return Some(id);
            }
        }

        // Канал сломан (writer-поток вышел при смерти воркера) — форс-перезапуск.
        self.alive.store(false, Ordering::SeqCst);
        if !self.respawn() {
            return None;
        }
        let inner = self.inner.borrow();
        match inner.as_ref() {
            Some(w) if w.req_tx.send_blocking((id, req)).is_ok() => Some(id),
            _ => None,
        }
    }
}
