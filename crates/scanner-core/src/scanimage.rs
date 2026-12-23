//! Бэкенд на основе CLI `scanimage` (SANE). Самый быстрый и надёжный путь для MVP:
//! не требует FFI, легко диагностируется, работает со всеми SANE-драйверами.

use std::io::{BufRead, BufReader, Read};
use std::net::{IpAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::backend::{DeviceCapabilities, ScanProgress, ScannerBackend, TestResult};
use crate::device::ScannerDevice;
use crate::errors::{Result, ScannerError};
use crate::options::{ScanMode, ScanOptions};

const KNOWN_VENDORS: &[&str] = &[
    "Brother", "Canon", "Epson", "HP", "Kyocera", "Lexmark", "Pantum", "Ricoh",
    "Samsung", "Xerox", "Fujitsu", "Avision", "Plustek", "Mustek", "AGFA",
    "UMAX", "Microtek", "OKI", "HP Inc.",
];

pub struct ScanimageBackend {
    cancel: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    /// Сериализация операций, пишущих в общий `self.child` (list/scan/preview).
    /// Проба возможностей (capabilities) сюда НЕ входит: она не трогает общее
    /// состояние и обязана идти параллельно — иначе проба недоступного
    /// сетевого устройства (до 30 с) блокировала выбор следующего сканера
    /// (симптом «выбираешь другой сканер — вся программа зависает»).
    op_lock: Mutex<()>,
}

/// Предохранитель сканирования: если scanimage завис (недоступное сетевое
/// устройство, полуоткрытый TCP), задание завершится ошибкой Timeout, а не
/// будет висеть вечно. Здоровые задания укладываются в минуты.
const SCAN_TIMEOUT: Duration = Duration::from_secs(30 * 60);

impl ScanimageBackend {
    pub fn new() -> Self {
        ScanimageBackend {
            cancel: Arc::new(AtomicBool::new(false)),
            child: Arc::new(Mutex::new(None)),
            op_lock: Mutex::new(()),
        }
    }

    /// Захват слота операции (устойчив к отравленному мьютексу после паники).
    fn op_guard(&self) -> std::sync::MutexGuard<'_, ()> {
        self.op_lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn bin() -> String {
        if let Ok(b) = std::env::var("SCANIMAGE_BIN") {
            if !b.trim().is_empty() {
                return b;
            }
        }
        // PATH бывает урезан (запуск из .desktop) — пробуем стандартные места.
        for p in ["/usr/bin/scanimage", "/usr/local/bin/scanimage", "/bin/scanimage"] {
            if Path::new(p).exists() {
                return p.to_string();
            }
        }
        "scanimage".into()
    }

    fn reset(&self) {
        self.cancel.store(false, Ordering::SeqCst);
    }

    /// Запуск команды с чтением stdout/stderr в отдельных потоках,
    /// опросом завершения и поддержкой отмены/таймаута.
    fn run(&self, args: &[String], timeout: Duration) -> Result<(String, String, Option<i32>)> {
        let mut cmd = Command::new(Self::bin());
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn().map_err(|e| ScannerError::Spawn(e.to_string()))?;
        let stdout = child.stdout.take().expect("stdout piped");
        let stderr = child.stderr.take().expect("stderr piped");
        *self.child.lock().unwrap() = Some(child);

        let so = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = BufReader::new(stdout).read_to_string(&mut s);
            s
        });
        let se = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = BufReader::new(stderr).read_to_string(&mut s);
            s
        });

        enum Outcome { Done(i32), Cancelled, Timeout }
        let outcome;
        let deadline = Instant::now() + timeout;
        loop {
            let mut guard = self.child.lock().unwrap();
            if let Some(child) = guard.as_mut() {
                match child.try_wait() {
                    Ok(Some(st)) => {
                        outcome = Outcome::Done(st.code().unwrap_or(-1));
                        break;
                    }
                    Ok(None) => {
                        if self.cancel.load(Ordering::SeqCst) {
                            let _ = child.kill();
                            let _ = child.wait();
                            outcome = Outcome::Cancelled;
                            break;
                        }
                        if Instant::now() > deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            outcome = Outcome::Timeout;
                            break;
                        }
                    }
                    Err(e) => return Err(ScannerError::Io(e)),
                }
            } else {
                outcome = Outcome::Cancelled;
                break;
            }
            drop(guard);
            std::thread::sleep(Duration::from_millis(60));
        }
        *self.child.lock().unwrap() = None;

        let out = so.join().unwrap_or_default();
        let err = se.join().unwrap_or_default();

        match outcome {
            Outcome::Done(code) => Ok((out, err, Some(code))),
            Outcome::Cancelled => Err(ScannerError::Cancelled),
            Outcome::Timeout => Err(ScannerError::Timeout),
        }
    }

    /// Похоже ли сообщение ошибки на отказ драйвера от геометрии кадра
    /// (-l/-t/-x/-y): тогда повторяем скан без этих опций.
    fn geometry_rejected(text: &str) -> bool {
        [
            "unrecognized option",
            "invalid option",
            "Invalid argument",
            "out of range",
            "Error during device I/O",
        ]
        .iter()
        .any(|m| text.contains(m))
    }

    /// Похоже ли сообщение на отказ ОТКРЫТЬ устройство (URI не отвечает,
    /// неверный или eSCL/WSD путь не существует). Для ручного устройства
    /// в этом случае пробуем следующий вариант URI (см. manual_uris).
    fn open_rejected(text: &str) -> bool {
        [
            "open of device",
            "Failed to open",
            "failed to open",
            "Invalid argument",
            "no SANE device",
            "Error during device I/O",
        ]
        .iter()
        .any(|m| text.contains(m))
    }

    /// Сбой, при котором имеет смысл докачать остаток стопа: страницы
    /// уже записывались, но пакет оборвался (типичное поведение
    /// sane-airscan у части МФУ на второй и далее страницах —
    /// «Error during device I/O», «Invalid argument»). Отказ опций,
    /// отмена и «податчик пуст» под докачку не попадают.
    fn resume_worthy(text: &str) -> bool {
        ["Error during device I/O", "Invalid argument"]
            .iter()
            .any(|m| text.contains(m))
    }

    /// Похоже ли на «в податчике кончились документы» — нормальное
    /// окончание многостраничного задания, а не сбой. Формулировки у
    /// драйверов разные («Out of documents», «no documents loaded»,
    /// «Document feeder empty», «out of paper»), набор маркеров широкий.
    fn feeder_empty_error(text: &str) -> bool {
        let lower = text.to_lowercase();
        [
            "out of documents",
            "out of document",
            "no documents",
            "no document",
            "document feeder empty",
            "feeder empty",
            "out of paper",
            "adf empty",
        ]
        .iter()
        .any(|m| lower.contains(m))
    }

    /// Удалить последнюю страницу каталога, если она не читается целиком:
    /// драйвер, оборвавший пакет посреди кадра, оставляет частично записанный
    /// файл — без проверки он попадает и в документ, и в счёт страниц при
    /// докачке (--batch-start начнёт СЛЕДУЮЩУЮ страницу, битая останется).
    /// Битый файл удаляется, докачка переписывает его заново.
    fn drop_truncated_tail(out_dir: &Path) {
        let Some(last) = collect_batch_files(out_dir).pop() else {
            return;
        };
        let ok = image::ImageReader::open(&last)
            .ok()
            .and_then(|r| r.with_guessed_format().ok())
            .and_then(|r| r.decode().ok())
            .is_some();
        if !ok {
            log::warn!("последняя страница {} не читается (обрыв посреди кадра) — удаляю, докачка перепишет", last.display());
            let _ = std::fs::remove_file(&last);
        }
    }

    /// Выполнить подготовленную команду scanimage и собрать страницы.
    /// `keep_existing` — докачка: существующие page-*.tiff сохраняются,
    /// счётчик PageDone продолжается с них.
    fn execute_scan(
        &self,
        args: Vec<String>,
        out_dir: &Path,
        use_batch: bool,
        manual_env: Option<(PathBuf, String)>,
        progress: &dyn Fn(ScanProgress),
        keep_existing: bool,
    ) -> Result<Vec<PathBuf>> {
        let mut cmd = Command::new(Self::bin());
        cmd.args(&args)
            .current_dir(out_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some((cfg_dir, _)) = &manual_env {
            cmd.env("SANE_CONFIG_DIR", cfg_dir);
        }
        // Диагностика: полный вызов scanimage в worker.log — по нему
        // пользователь вместе с журналом сразу видит, какие опции ушли
        // в драйвер и на каком устройстве остановились.
        log::info!(
            "scanimage: {}{}",
            args.join(" "),
            match &manual_env {
                Some((_, name)) => format!("  [{name}]"),
                None => String::new(),
            }
        );

        // Планшет: единственная страница уходит в stdout — перенаправим в файл.
        let out_file = if !use_batch {
            Some(out_dir.join("page-0001.tiff"))
        } else {
            None
        };

        // Чистим файлы ПРЕДЫДУЩЕЙ попытки (retry без геометрии идёт в тот же
        // каталог): иначе collect_batch_files вернёт старые страницы, GUI
        // получит PageDone по уже добавленным файлам — дубли в документе.
        // Докачка середины пакета (keep_existing) наоборот сохраняет их:
        // нумерация продолжается с уже записанных страниц.
        let existing = collect_batch_files(out_dir);
        if keep_existing {
            log::info!(
                "докачка пакета: {} страниц уже записано, нумерация продолжается",
                existing.len()
            );
        } else {
            for f in &existing {
                let _ = std::fs::remove_file(f);
            }
        }

        let mut child = cmd.spawn().map_err(|e| ScannerError::Spawn(e.to_string()))?;
        let stdout = child.stdout.take().expect("stdout piped");
        let stderr = child.stderr.take().expect("stderr piped");
        *self.child.lock().unwrap() = Some(child);

        let cancel = self.cancel.clone();

        // stdout: ADF — счётчик строк --batch-print; планшет — писатель в файл.
        let (batch_reader, single_writer) = if use_batch {
            let h = std::thread::spawn(move || {
                let mut n = 0u32;
                for line in BufReader::new(stdout).lines().map_while(|l| l.ok()) {
                    if !line.trim().is_empty() {
                        n += 1;
                    }
                }
                n
            });
            (Some(h), None)
        } else {
            let path = out_file.expect("flatbed output path");
            let h = std::thread::spawn(move || {
                use std::io::{Read, Write};
                let mut total = 0usize;
                if let Ok(mut file) = std::fs::File::create(&path) {
                    let mut buf = [0u8; 64 * 1024];
                    let mut reader = BufReader::new(stdout);
                    loop {
                        match reader.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(k) => {
                                if file.write_all(&buf[..k]).is_err() {
                                    break;
                                }
                                total += k;
                            }
                        }
                    }
                }
                (path, total)
            });
            (None, Some(h))
        };

        let se = std::thread::spawn(move || {
            let mut collected = String::new();
            for line in BufReader::new(stderr).lines().map_while(|l| l.ok()) {
                collected.push_str(&line);
                collected.push('\n');
            }
            collected
        });

        // Отслеживаем появление страниц (ADF) для прогресса. При докачке
        // уже записанные страницы предзаполнены: PageDone по ним GUI уже
        // получал, повторные события дали бы дубли в документе.
        let mut seen: std::collections::HashSet<PathBuf> = existing.into_iter().collect();
        // Размеры файлов между опросами: scanimage пишет кадр в файл
        // несколько секунд, и PageDone по частично записанному TIFF даёт
        // в GUI сломанный эскиз. Страница считается готовой, когда размер
        // устоялся между соседними опросами.
        let mut sizes: std::collections::HashMap<PathBuf, u64> = std::collections::HashMap::new();

        // Сердцебиение: раз в BEAT_INTERVAL шлём беззначный прогресс
        // (percent < 0). GUI по нему понимает, что задание живо, и не
        // срывает его сторожем во время долгой легальной паузы (прогрев,
        // медленный планшет, пост-обработка страниц).
        const BEAT_INTERVAL: Duration = Duration::from_secs(10);
        let mut last_beat = Instant::now();
        // Первое сердцебиение сразу: GUI обновляет статус («Сканирование…
        // N с») и понимает, что задание стартовало, ещё до первой страницы.
        progress(ScanProgress::PageProgress(0, -1.0));

        enum Outcome {
            Done(bool),
            Cancelled,
            Timeout,
        }
        let outcome;
        let deadline = Instant::now() + SCAN_TIMEOUT;
        loop {
            {
                let mut guard = self.child.lock().unwrap();
                let Some(c) = guard.as_mut() else {
                    outcome = Outcome::Cancelled;
                    break;
                };
                match c.try_wait() {
                    Ok(Some(st)) => {
                        let _ = c.wait();
                        outcome = Outcome::Done(st.success());
                        break;
                    }
                    Ok(None) => {
                        if cancel.load(Ordering::SeqCst) {
                            let _ = c.kill();
                            let _ = c.wait();
                            outcome = Outcome::Cancelled;
                            break;
                        }
                        if Instant::now() > deadline {
                            log::warn!("scanimage не завершился за {} минут — прерываем", SCAN_TIMEOUT.as_secs() / 60);
                            let _ = c.kill();
                            let _ = c.wait();
                            outcome = Outcome::Timeout;
                            break;
                        }
                    }
                    Err(e) => return Err(ScannerError::Io(e)),
                }
            }
            if use_batch {
                for f in collect_batch_files(out_dir) {
                    let sz = std::fs::metadata(&f).map(|m| m.len()).unwrap_or(0);
                    let prev = sizes.insert(f.clone(), sz);
                    if sz > 0 && prev == Some(sz) && seen.insert(f.clone()) {
                        log::info!(
                            "страница {} записана: {} ({sz} байт)",
                            seen.len(),
                            f.display()
                        );
                        progress(ScanProgress::PageDone(seen.len() as u32, f));
                    }
                }
            }
            if last_beat.elapsed() >= BEAT_INTERVAL {
                last_beat = Instant::now();
                progress(ScanProgress::PageProgress(0, -1.0));
            }
            std::thread::sleep(Duration::from_millis(300));
        }

        // Финальный выгон страниц: последняя страница могла появиться в
        // паузе между опросами (гонка с выходом scanimage), а у планшета
        // PageDone не отправлялся вовсе — документ оставался пустым
        // («пока нет страниц») при успешно завершённом скане.
        if matches!(outcome, Outcome::Done(_)) && use_batch {
            for f in collect_batch_files(out_dir) {
                if seen.insert(f.clone()) {
                    let sz = std::fs::metadata(&f).map(|m| m.len()).unwrap_or(0);
                    log::info!(
                        "страница {} записана (финал): {} ({sz} байт)",
                        seen.len(),
                        f.display()
                    );
                    progress(ScanProgress::PageDone(seen.len() as u32, f));
                }
            }
        }

        if let Some(h) = batch_reader {
            let _ = h.join();
        }
        let single = single_writer.and_then(|h| h.join().ok());
        let stderr_text = se.join().unwrap_or_default();
        *self.child.lock().unwrap() = None;

        // Страница планшета: теперь известен её размер — отправляем PageDone.
        if matches!(outcome, Outcome::Done(_)) {
            if let Some((ref path, total)) = single {
                if total > 0 {
                    progress(ScanProgress::PageDone(1, path.clone()));
                }
            }
        }

        let result: Result<Vec<PathBuf>> = match outcome {
            Outcome::Cancelled => Err(ScannerError::Cancelled),
            Outcome::Timeout => Err(ScannerError::Timeout),
            Outcome::Done(true) => {
                let mut files: Vec<PathBuf> = if use_batch {
                    collect_batch_files(out_dir)
                } else {
                    Vec::new()
                };
                if let Some((path, total)) = single {
                    if total > 0 {
                        files.push(path);
                    }
                }
                if files.is_empty() {
                    return Err(ScannerError::Sane(if stderr_text.trim().is_empty() {
                        "сканер не вернул изображений".into()
                    } else {
                        stderr_text.trim().lines().last().unwrap_or("").to_string()
                    }));
                }
                Ok(files)
            }
            Outcome::Done(false) => {
                if self.cancel.load(Ordering::SeqCst) {
                    return Err(ScannerError::Cancelled);
                }
                // Часть драйверов завершает пакет ошибкой «податчик пуст» уже
                // ПОСЛЕ записи всех страниц: scanimage выходит с ненулевым
                // кодом, а страницы на диске. Такой пакет считаем успешным,
                // иначе пользователь получает «скан не удался» и документ без
                // страниц, хотя всё отсканировано.
                if use_batch {
                    let files = collect_batch_files(out_dir);
                    let feeder_empty = Self::feeder_empty_error(&stderr_text);
                    if !files.is_empty() && feeder_empty {
                        log::info!(
                            "податчик опустел после {} страниц — завершаем пакет как успешный",
                            files.len()
                        );
                        return Ok(files);
                    }
                }
                let msg = stderr_text
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .last()
                    .unwrap_or("scanimage завершился с ошибкой");
                log::warn!("scanimage завершился с ошибкой: {msg}");
                Err(ScannerError::Sane(msg.to_string()))
            }
        };
        result
    }

    /// Последний рубеж постраничного добора: scanimage на КАЖДЫЙ лист
    /// отдельным запуском (новая SANE-сессия), пока податчик не опустеет.
    ///
    /// Докачка `--batch-start` (см. run_attempt) ограничена MAX_RESUMES:
    /// если драйвер рвёт пакет на КАЖДОМ листе (типично для части МФУ
    /// sane-airscan/eSCL — Ricoh, Pantum), 4 докачки дают лишь ~5 страниц
    /// из всего стопа. По отдельности каждый лист сканируется нормально,
    /// поэтому добираем остаток одиночными запусками.
    ///
    /// Возвращает (сколько страниц добавлено, ошибка останова). Ошибка
    /// «податчик пуст» и успешный запуск без кадра считаются нормальным
    /// окончанием (None). Каждая страница сопровождается PageStarted →
    /// PageDone, поэтому GUI показывает ход задания по листам.
    fn scan_pages_one_by_one(
        &self,
        args: Vec<String>,
        out_dir: &Path,
        start_page: u32,
        manual_env: Option<(PathBuf, String)>,
        progress: &dyn Fn(ScanProgress),
    ) -> (u32, Option<ScannerError>) {
        // Защита от бесконечного цикла на «вечно голодном» драйвере.
        const MAX_FALLBACK_PAGES: u32 = 200;

        let mut added: u32 = 0;
        let mut page = start_page;
        loop {
            if page > MAX_FALLBACK_PAGES {
                return (
                    added,
                    Some(ScannerError::Other(format!(
                        "достигнут предел постраничного добора ({MAX_FALLBACK_PAGES} страниц)"
                    ))),
                );
            }
            if self.cancel.load(Ordering::SeqCst) {
                return (added, Some(ScannerError::Cancelled));
            }

            progress(ScanProgress::PageStarted(page));
            log::info!("постраничный добор: страница {page} (одиночный запуск scanimage)");

            let out_file = out_dir.join(format!("page-{page:04}.tiff"));
            let mut cmd = Command::new(Self::bin());
            cmd.args(&args)
                .current_dir(out_dir)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if let Some((cfg_dir, _)) = &manual_env {
                cmd.env("SANE_CONFIG_DIR", cfg_dir);
            }
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => return (added, Some(ScannerError::Spawn(e.to_string()))),
            };
            let stdout = child.stdout.take().expect("stdout piped");
            let stderr = child.stderr.take().expect("stderr piped");
            *self.child.lock().unwrap() = Some(child);

            // Кадр уходит в stdout — пишем прямо в файл страницы.
            let writer_out = out_file.clone();
            let writer = std::thread::spawn(move || {
                use std::io::{Read as _, Write as _};
                let mut total = 0usize;
                if let Ok(mut file) = std::fs::File::create(&writer_out) {
                    let mut buf = [0u8; 64 * 1024];
                    let mut reader = BufReader::new(stdout);
                    loop {
                        match reader.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(k) => {
                                if file.write_all(&buf[..k]).is_err() {
                                    break;
                                }
                                total += k;
                            }
                        }
                    }
                }
                total
            });
            let se = std::thread::spawn(move || {
                let mut s = String::new();
                for line in BufReader::new(stderr).lines().map_while(|l| l.ok()) {
                    s.push_str(&line);
                    s.push('\n');
                }
                s
            });

            // Ожидание с отменой/таймаутом/сердцебиением — как в execute_scan.
            let cancel = self.cancel.clone();
            enum Wait {
                Done(bool),
                Cancelled,
                Timeout,
            }
            const BEAT: Duration = Duration::from_secs(10);
            let deadline = Instant::now() + SCAN_TIMEOUT;
            let mut last_beat = Instant::now();
            let outcome;
            loop {
                {
                    let mut guard = self.child.lock().unwrap();
                    let Some(c) = guard.as_mut() else {
                        outcome = Wait::Cancelled;
                        break;
                    };
                    match c.try_wait() {
                        Ok(Some(st)) => {
                            let _ = c.wait();
                            outcome = Wait::Done(st.success());
                            break;
                        }
                        Ok(None) => {
                            if cancel.load(Ordering::SeqCst) {
                                let _ = c.kill();
                                let _ = c.wait();
                                outcome = Wait::Cancelled;
                                break;
                            }
                            if Instant::now() > deadline {
                                log::warn!(
                                    "постраничный добор: scanimage не завершился за {} минут",
                                    SCAN_TIMEOUT.as_secs() / 60
                                );
                                let _ = c.kill();
                                let _ = c.wait();
                                outcome = Wait::Timeout;
                                break;
                            }
                        }
                        Err(e) => {
                            let _ = se.join();
                            return (added, Some(ScannerError::Io(e)));
                        }
                    }
                }
                if last_beat.elapsed() >= BEAT {
                    last_beat = Instant::now();
                    progress(ScanProgress::PageProgress(0, -1.0));
                }
                std::thread::sleep(Duration::from_millis(200));
            }

            let total = writer.join().unwrap_or(0);
            let stderr_text = se.join().unwrap_or_default();
            *self.child.lock().unwrap() = None;

            // Битый или пустой кадр не оставляем: пустой/недописанный файл
            // попал бы в документ как «страница» (Failed.files собирает все
            // page-*.tiff каталога).
            if !(matches!(outcome, Wait::Done(true)) && total > 0) {
                let _ = std::fs::remove_file(&out_file);
            }

            match outcome {
                Wait::Cancelled => return (added, Some(ScannerError::Cancelled)),
                Wait::Timeout => return (added, Some(ScannerError::Timeout)),
                Wait::Done(true) => {
                    if total > 0 {
                        progress(ScanProgress::PageDone(page, out_file));
                        added += 1;
                        page += 1;
                        continue;
                    }
                    // Успешный запуск без изображения: страниц больше нет.
                    return (added, None);
                }
                Wait::Done(false) => {
                    if self.cancel.load(Ordering::SeqCst) {
                        return (added, Some(ScannerError::Cancelled));
                    }
                    if Self::feeder_empty_error(&stderr_text) {
                        // Податчик опустел — нормальный конец многостраничного
                        // задания (в пакетном режиме scanimage заканчивает так же).
                        return (added, None);
                    }
                    let msg = stderr_text
                        .lines()
                        .rev()
                        .find(|l| !l.trim().is_empty())
                        .unwrap_or("scanimage завершился с ошибкой")
                        .to_string();
                    log::warn!("постраничный добор: запуск страницы {page} не удался: {msg}");
                    return (added, Some(ScannerError::Sane(msg)));
                }
            }
        }
    }
}

impl Default for ScanimageBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl ScannerBackend for ScanimageBackend {
    fn list_devices(&self) -> Result<Vec<ScannerDevice>> {
        let _op = self.op_guard();
        self.reset();
        let args = vec!["-L".to_string()];
        let (stdout, stderr, _code) = self.run(&args, Duration::from_secs(90))?;
        let devices = parse_device_list(&stdout);
        if devices.is_empty() {
            // Диагностика: почему scanimage не видит устройств (нет бэкенда,
            // нет прав на USB, не настроен сетевой бэкенд и т.п.).
            let tail: String = stderr
                .lines()
                .filter(|l| !l.trim().is_empty())
                .last()
                .unwrap_or("")
                .to_string();
            if !tail.is_empty() {
                crate::config::append_log(&format!(
                    "scanimage -L: 0 устройств; scanimage сказал: {tail}"
                ));
            }
        }
        Ok(devices)
    }

    fn capabilities(&self, device: &str) -> Result<DeviceCapabilities> {
        // Без op_lock и без reset(): проба не пишет в общий self.child и не
        // трогает флаг отмены скана, поэтому несколько проб (и проба во время
        // скана) безопасно идут параллельно.
        // Устройство, добавленное вручную по IP — работаем через временный конфиг.
        if let Some((proto, ip, port, alias, uri)) = parse_manual(device) {
            let (ip, port) = resolve_manual_endpoint(&ip, &port, &proto)?;
            // Точный URI нужен для МФУ с нестандартным портом/путём eSCL
            // (Ricoh, Pantum); если и он не открывается — перебираем
            // варианты (escl ↔ wsd, другой порт) в порядке приоритета.
            let uris = manual_uris(&proto, &ip, &port, uri.as_deref());
            let candidates = manual_configs(&alias, &uris)?;
            let mut last_err: Option<ScannerError> = None;
            for (uri, (cfg_dir, sane_name)) in uris.iter().zip(&candidates) {
                let args = vec![
                    "--help".to_string(),
                    "-d".to_string(),
                    sane_name.clone(),
                ];
                let mut cmd = Command::new(Self::bin());
                cmd.args(&args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .env("SANE_CONFIG_DIR", cfg_dir);
                let (stdout, stderr, code) = match run_capture(cmd, Duration::from_secs(30)) {
                    Ok(r) => r,
                    Err(e) => {
                        last_err = Some(e);
                        break;
                    }
                };
                // scanimage печатает опции устройства только если оно открылось.
                // Пустой stdout с ненулевым кодом = устройство недоступно —
                // пробуем следующий вариант URI.
                if !stdout.trim().is_empty() || code == Some(0) {
                    remember_good_uri(&proto, &ip, uri);
                    return Ok(parse_capabilities(&stdout));
                }
                let tail = stderr
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("scanimage вернул пустой вывод")
                    .to_string();
                let err = ScannerError::Sane(format!("scanimage: {tail}"));
                if !Self::open_rejected(&err.to_string()) {
                    last_err = Some(err);
                    break;
                }
                log::warn!("URI не открылся ({err}); пробуем следующий вариант URI");
                last_err = Some(err);
            }
            let err = last_err.unwrap_or_else(|| {
                ScannerError::Sane("scanimage: устройство не открылось".into())
            });
            return Err(manual_hint(device, err));
        }

        let args = vec!["--help".to_string(), "-d".to_string(), device.to_string()];
        // run_capture, а не self.run: self.run пишет в общий self.child,
        // а проба обязана работать параллельно со сканом и другими пробами.
        let mut cmd = Command::new(Self::bin());
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (stdout, stderr, code) = run_capture(cmd, Duration::from_secs(30))
            .map_err(|e| manual_hint(device, e))?;
        // scanimage печатает опции устройства только если оно открылось.
        // Пустой stdout с ненулевым кодом = устройство недоступно; раньше
        // мы возвращали «пустые возможности» с Ok — устройство выглядело
        // рабочим с дефолтными настройками, а реальная ошибка SANE
        // (например, недоступный airscan-хост) была видна только в журнале.
        if stdout.trim().is_empty() && code != Some(0) {
            let tail = stderr
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("scanimage вернул пустой вывод")
                .to_string();
            return Err(manual_hint(
                device,
                ScannerError::Sane(format!("scanimage: {tail}")),
            ));
        }
        Ok(parse_capabilities(&stdout))
    }

    fn scan(
        &self,
        device: &str,
        options: &ScanOptions,
        out_dir: &Path,
        progress: &dyn Fn(ScanProgress),
    ) -> Result<Vec<PathBuf>> {
        options.validate()?;
        let _op = self.op_guard();
        self.reset();
        std::fs::create_dir_all(out_dir)?;
        log::info!(
            "задание сканирования: устройство {device}, {options:?}, каталог {}",
            out_dir.display()
        );
        // Первое сердцебиение: GUI сразу показывает «Сканирование… N с»
        // даже во время долгой подготовки (проверка портов, capabilities).
        progress(ScanProgress::PageProgress(0, -1.0));

        // Устройство по IP: временные конфиги + airscan:<alias>. Для МФУ,
        // чей eSCL живёт на нестандартном порту/пути или только в WSD, один
        // синтезированный URI не открывается — готовим список кандидатов
        // (пользовательский → airscan-discover → синтез eSCL → WSD) и
        // перебираем, пока какой-нибудь не откроется.
        // Вместе с конфигами несём (proto, ip, uris): рабочий URI запоминаем
        // в кэше, чтобы следующее задание не перебирало кандидатов заново.
        let manual: Option<(Vec<(PathBuf, String)>, String, String, Vec<String>)> =
            if let Some((proto, ip, port, alias, uri)) = parse_manual(device) {
                let (ip, port) = resolve_manual_endpoint(&ip, &port, &proto)?;
                let uris = manual_uris(&proto, &ip, &port, uri.as_deref());
                log::info!("кандидаты URI ручного устройства: {uris:?}");
                let configs = manual_configs(&alias, &uris)?;
                Some((configs, proto, ip, uris))
            } else {
                None
            };

        // Реальные значения режима/источника драйвера («24bit Color»,
        // «Automatic Document Feeder», …): канонические имена принимает
        // не каждый бэкенд. Сбой --help не фатален — пробуем канонические.
        let caps = match self.capabilities(device) {
            Ok(c) => Some(c),
            Err(ScannerError::Cancelled) => return Err(ScannerError::Cancelled),
            Err(e) => {
                log::warn!("capabilities before scan: {e}");
                None
            }
        };
        let mode_name = caps
            .as_ref()
            .and_then(|c| {
                c.modes.iter().position(|m| *m == options.mode)
                    .and_then(|i| c.mode_names.get(i).cloned())
            })
            .unwrap_or_else(|| options.mode.scanimage_name().to_string());
        let source_name = caps
            .as_ref()
            .and_then(|c| {
                c.sources.iter().position(|s| *s == options.source)
                    .and_then(|i| c.source_names.get(i).cloned())
            });
        // Планшет: явное значение, если драйвер его назвал (иначе драйвер
        // мог остаться в режиме ADF по умолчанию); для ADF — сырое или каноническое.
        let source_arg = match options.source {
            crate::options::ScanSource::Flatbed => source_name,
            _ => source_name.or_else(|| options.source.scanimage_name().map(|s| s.to_string())),
        };

        let use_batch = options.source != crate::options::ScanSource::Flatbed;

        // Геометрия кадра (-l/-t/-x/-y в мм): планшет и податчик с явным
        // форматом. «Максимальный» оставляет устройству собственную область.
        // Некоторые драйверы эти опции отвергают — тогда повторяем без них.
        let wants_geometry = options.format != crate::options::PageFormat::Max;
        let build_args = |dev: &str, with_geometry: bool, batch_start: Option<u32>| -> Vec<String> {
            let mut args: Vec<String> = vec![
                "-d".into(), dev.to_string(),
                "--format".into(), "tiff".into(),
                "--resolution".into(), options.resolution.to_string(),
                "--mode".into(), mode_name.clone(),
            ];
            if let Some(src) = &source_arg {
                args.push("--source".into());
                args.push(src.clone());
            }
            if with_geometry {
                let (w, h) = options.format.size_mm();
                args.extend([
                    "-l".to_string(), "0".to_string(),
                    "-t".to_string(), "0".to_string(),
                    "-x".to_string(), format!("{w}"),
                    "-y".to_string(), format!("{h}"),
                ]);
            }
            if use_batch {
                // ADF: пакетный режим, имена страниц печатает --batch-print.
                args.push("--batch=page-%04d.tiff".into());
                args.push("--batch-print".into());
                // Докачка после сбоя середины пакета: нумерация продолжается
                // с уже записанных страниц, существующие файлы не трогаются.
                if let Some(s) = batch_start {
                    args.push(format!("--batch-start={s}"));
                }
            }
            args
        };

        // Повтор без геометрии оправдан ТОЛЬКО если страницы ещё не
        // писались: отказ опций (-l/-t/-x/-y) происходит при их разборе,
        // ДО первого кадра. Ошибка в середине пакета («Invalid argument»,
        // «Error during device I/O» на второй и далее страницах) под
        // эти шаблоны тоже попадает, но повтор с очисткой каталога
        // удалил бы уже отсканированные страницы.
        //
        // Сбой СЕРЕДИНЫ пакета (страницы записаны, податчик ещё не пуст) —
        // типичное поведение sane-airscan у части МФУ: пакет обрывается на
        // второй странице, в документе остаётся одна. Докачиваем остаток
        // стопа продолжением нумерации (--batch-start), не трогая
        // записанные страницы.
        let run_attempt =
            |name: &str, env: Option<(PathBuf, String)>, progress: &dyn Fn(ScanProgress)|
         -> Result<Vec<PathBuf>> {
            const MAX_RESUMES: u32 = 4;
            // «Чистых» прогонов может быть много: устройство «по странице
            // за прогон» отдаёт стек за N запусков scanimage.
            const MAX_RUNS: u32 = 60;
            let mut with_geometry = wants_geometry;
            let mut resumes = 0u32;
            let mut runs = 0u32;
            loop {
                runs += 1;
                let written = collect_batch_files(out_dir).len();
                let start = if use_batch && written > 0 {
                    Some(written as u32 + 1)
                } else {
                    None
                };
                let mut r = self.execute_scan(
                    build_args(name, with_geometry, start),
                    out_dir,
                    use_batch,
                    env.clone(),
                    progress,
                    start.is_some(),
                );
                if wants_geometry {
                    if let Err(e) = &r {
                        if written == 0
                            && collect_batch_files(out_dir).is_empty()
                            && Self::geometry_rejected(&e.to_string())
                        {
                            log::warn!("драйвер отклонил геометрию кадра, повтор без неё: {e}");
                            with_geometry = false;
                            r = self.execute_scan(
                                build_args(name, false, None),
                                out_dir,
                                use_batch,
                                env.clone(),
                                progress,
                                false,
                            );
                        }
                    }
                }
                match r {
                    Ok(files) => {
                        // Чистое завершение с новыми страницами НЕ гарантирует,
                        // что податчик опустел: часть МФУ (Pantum, Ricoh через
                        // sane-airscan) отдаёт за один запуск scanimage только
                        // первую страницу стека и выходит с кодом 0 — задание
                        // из одного прогона оставляло в документе одну страницу
                        // при полностью просканированном стопе. Продолжаем
                        // прогонами (--batch-start продолжает нумерацию), пока
                        // появляются новые страницы; здоровое устройство на
                        // следующем прогоне сразу отвечает «податчик пуст»
                        // (одна проверка ~1-3 с).
                        if use_batch
                            && files.len() > written
                            && runs < MAX_RUNS
                            && !self.cancel.load(Ordering::SeqCst)
                        {
                            log::info!(
                                "пакет завершён (code 0) с новыми страницами: {} из {}; \
                                 податчик мог не опустеть — продолжаем",
                                files.len(),
                                written
                            );
                            continue;
                        }
                        log::info!("пакет завершён: {} страниц", files.len());
                        return Ok(files);
                    }
                    Err(e) => {
                        let now = collect_batch_files(out_dir).len();
                        // Продолжающий прогон: «податчик пуст» при 0 новых
                        // страниц — нормальное окончание задания; драйвер
                        // без --batch-start («unrecognized option») тоже не
                        // должен терять уже собранные страницы.
                        if use_batch && written > 0 && now == written {
                            let msg = e.to_string().to_lowercase();
                            let feeder_empty = Self::feeder_empty_error(&e.to_string())
                                || msg.contains("сканер не вернул изображений")
                                || msg.contains("scanned 0 pages");
                            let option_rejected = msg.contains("unrecognized option")
                                || msg.contains("invalid option");
                            if feeder_empty || option_rejected {
                                log::info!(
                                    "продолжение остановлено ({}): страниц {}",
                                    if feeder_empty {
                                        "податчик пуст"
                                    } else {
                                        "опция не поддержана"
                                    },
                                    now
                                );
                                return Ok(collect_batch_files(out_dir));
                            }
                        }
                        if use_batch
                            && now > written
                            && Self::resume_worthy(&e.to_string())
                        {
                            // Обрыв посреди кадра оставляет частично записанный
                            // файл: без проверки он попал бы в документ битым
                            // и сдвинул нумерацию докачки. Битую «хвостовую»
                            // страницу удаляем — докачка перепишет её заново.
                            Self::drop_truncated_tail(out_dir);
                            let tail = collect_batch_files(out_dir).len();
                            if resumes < MAX_RESUMES {
                                resumes += 1;
                                log::warn!(
                                    "сбой середины пакета ({e}); записано {tail} страниц — \
                                     докачиваем с страницы {}",
                                    tail + 1
                                );
                                std::thread::sleep(Duration::from_millis(500));
                                continue;
                            }
                            // Последний рубеж: лимит докачек исчерпан (драйвер
                            // рвёт пакет на каждом листе) — добираем остаток
                            // одиночными запусками scanimage до «податчик пуст».
                            let single_args: Vec<String> =
                                build_args(name, with_geometry, None)
                                    .into_iter()
                                    .filter(|a| !a.starts_with("--batch"))
                                    .collect();
                            let (added, stop) = self.scan_pages_one_by_one(
                                single_args,
                                out_dir,
                                (tail + 1) as u32,
                                env.clone(),
                                progress,
                            );
                            if added > 0 {
                                if let Some(s) = &stop {
                                    if !matches!(s, ScannerError::Cancelled) {
                                        log::warn!(
                                            "постраничный добор остановился: {s} (собрано {added})"
                                        );
                                    }
                                }
                                let files = collect_batch_files(out_dir);
                                if !files.is_empty() {
                                    log::info!(
                                        "постраничный добор собрал весь стоп: {} страниц",
                                        files.len()
                                    );
                                    return Ok(files);
                                }
                            }
                        }
                        return Err(e);
                    }
                }
            }
        };

        let mut result = None;
        match &manual {
            None => {
                result = Some(run_attempt(device, None, progress));
            }
            Some((candidates, proto, ip, uris)) => {
                let n = candidates.len();
                for (i, (cfg, name)) in candidates.iter().enumerate() {
                    log::info!("кандидат URI {}/{}: {}", i + 1, n, name);
                    let r = run_attempt(name, Some((cfg.clone(), name.clone())), progress);
                    match r {
                        Ok(files) => {
                            // URI открылся и отсканировал страницы — запоминаем
                            // в кэше: следующее задание начнёт с него.
                            if let Some(uri) = uris.get(i) {
                                remember_good_uri(proto, ip, uri);
                            }
                            result = Some(Ok(files));
                            break;
                        }
                        Err(e) => {
                            // URI не открылся (устройство по IP добавлено, но
                            // eSCL/WSD живёт по другому адресу): страницы ещё
                            // не писались — пробуем следующий вариант URI.
                            let empty = collect_batch_files(out_dir).is_empty();
                            if empty && i + 1 < n && Self::open_rejected(&e.to_string()) {
                                log::warn!(
                                    "URI не открылся ({e}); пробуем следующий вариант URI"
                                );
                                continue;
                            }
                            result = Some(Err(e));
                            break;
                        }
                    }
                }
            }
        }
        let result = result.unwrap_or_else(|| {
            Err(ScannerError::Sane("сканер не вернул изображений".into()))
        });
        result.map_err(|e| manual_hint(device, e))
    }

    fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.child.lock() {
            if let Some(child) = guard.as_mut() {
                let _ = child.kill();
            }
        }
    }

    /// Предпросмотр: одна страница с планшета в низком DPI, формат PNG.
    /// Не использует --batch — единственный кадр уходит в stdout.
    fn preview(&self, device: &str, dpi: u32, out_dir: &Path) -> Result<PathBuf> {
        let _op = self.op_guard();
        self.reset();
        std::fs::create_dir_all(out_dir)?;
        let dpi = dpi.clamp(50, 300).max(50);

        let mut env_dir: Option<PathBuf> = None;
        let sane_device = if let Some((proto, ip, port, alias, uri)) = parse_manual(device) {
            let (ip, port) = resolve_manual_endpoint(&ip, &port, &proto)?;
            let (cfg, sane_name) = prepare_manual_config(&proto, &ip, &port, &alias, uri.as_deref())?;
            env_dir = Some(cfg);
            sane_name
        } else {
            device.to_string()
        };

        let args = vec![
            "-d".to_string(),
            sane_device,
            "--format".to_string(),
            "png".to_string(),
            "--resolution".to_string(),
            dpi.to_string(),
        ];
        let mut cmd = Command::new(Self::bin());
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(cfg) = &env_dir {
            cmd.env("SANE_CONFIG_DIR", cfg);
        }
        let mut child = cmd.spawn().map_err(|e| ScannerError::Spawn(e.to_string()))?;
        let stdout = child.stdout.take().expect("stdout piped");
        let stderr = child.stderr.take().expect("stderr piped");
        *self.child.lock().unwrap() = Some(child);

        let out_path = out_dir.join("preview.png");
        let writer = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let mut total = 0usize;
            if let Ok(mut file) = std::fs::File::create(&out_path) {
                let mut buf = [0u8; 64 * 1024];
                let mut reader = BufReader::new(stdout);
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(k) => {
                            if file.write_all(&buf[..k]).is_err() {
                                break;
                            }
                            total += k;
                        }
                    }
                }
            }
            (out_path, total)
        });
        let se = std::thread::spawn(move || {
            let mut collected = String::new();
            for line in BufReader::new(stderr).lines().map_while(|l| l.ok()) {
                collected.push_str(&line);
                collected.push('\n');
            }
            collected
        });

        // Ожидание завершения с учётом отмены.
        loop {
            let mut guard = self.child.lock().unwrap();
            let Some(c) = guard.as_mut() else {
                let _ = writer.join();
                return Err(ScannerError::Cancelled);
            };
            match c.try_wait() {
                Ok(Some(_)) => {
                    let _ = c.wait();
                    break;
                }
                Ok(None) => {
                    if self.cancel.load(Ordering::SeqCst) {
                        let _ = c.kill();
                        let _ = c.wait();
                        let _ = writer.join();
                        return Err(ScannerError::Cancelled);
                    }
                }
                Err(e) => return Err(ScannerError::Io(e)),
            }
            drop(guard);
            std::thread::sleep(Duration::from_millis(150));
        }

        let (path, total) = writer.join().unwrap_or((out_dir.join("preview.png"), 0));
        *self.child.lock().unwrap() = None;
        if total == 0 {
            let err = se.join().unwrap_or_default();
            return Err(ScannerError::Sane(if err.trim().is_empty() {
                "сканер не вернул изображение предпросмотра".into()
            } else {
                err.trim().lines().last().unwrap_or("").to_string()
            }));
        }
        Ok(path)
    }

    fn test_ip(&self, address: &str, protocol: &str) -> Result<TestResult> {
        // Допускаем "IP", "IP:порт" и полный URI (escl:http://IP:80/eSCL) —
        // его удобно вставить прямо из вывода airscan-discover.
        let trimmed = address.trim();
        let host_part = if let Some(pos) = trimmed.find("://") {
            let authority = trimmed[pos + 3..]
                .split('/')
                .next()
                .unwrap_or(&trimmed[pos + 3..]);
            authority.split(':').next().unwrap_or(authority).to_string()
        } else {
            trimmed.split(':').next().unwrap_or(trimmed).to_string()
        };
        let ip: IpAddr = host_part
            .parse()
            .map_err(|_| ScannerError::Other(format!("некорректный IP-адрес: {address}")))?;
        let ip_str = ip.to_string();

        // 1. Попытка найти устройство через airscan-discover (если установлен):
        //    получаем и точное имя, и полный URI (протокол+порт+путь).
        if let Ok(out) = Command::new("airscan-discover").output() {
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            if let Some((name, uri)) = discover_device_for_ip(&text, &ip_str) {
                return Ok(TestResult {
                    ok: true,
                    device_name: Some(name.clone()),
                    uri: Some(uri.clone()),
                    message: format!(
                        "найдено через airscan-discover: {name} / found via airscan-discover\nURI: {uri}"
                    ),
                });
            }
        }

        // 2. TCP-проверка типовых портов сканеров + HTTP-проба eSCL.
        let ports: &[u16] = match protocol {
            "wsd" => &[5357, 80, 8080],
            "escl" => &[80, 8080, 9090, 443],
            _ => &[80, 8080, 9090, 631, 5357],
        };
        for port in ports {
            let addr = std::net::SocketAddr::new(ip, *port);
            if TcpStream::connect_timeout(&addr, Duration::from_millis(1500)).is_ok() {
                // eSCL-подтверждение: GET /eSCL должен вернуть XML возможностей.
                let (note, uri) = if protocol != "wsd" && http_probe_escl(ip, *port) {
                    (
                        format!(
                            "; eSCL подтверждён / eSCL confirmed: escl:http://{ip_str}:{port}/eSCL"
                        ),
                        Some(format!("escl:http://{ip_str}:{port}/eSCL")),
                    )
                } else {
                    (String::new(), None)
                };
                return Ok(TestResult {
                    ok: true,
                    device_name: None,
                    uri,
                    message: format!("порт {port} отвечает / port {port} responds{note}"),
                });
            }
        }
        Ok(TestResult {
            ok: false,
            device_name: None,
            uri: None,
            message: [
                "Ни один порт сканера не отвечает. Проверьте IP-адрес и сеть;",
                "на МФУ включите сканирование eSCL/AirScan или WSD (веб-интерфейс принтера).",
                "Для USB-сканеров с фирменным протоколом установите SANE-драйвер производителя",
                "(sane-airscan обычно ставится так: sudo dnf install sane-airscan).",
                "",
                "No scanner port responded. Check the IP and network; enable eSCL/AirScan or WSD",
                "scanning on the MFP (its web UI). For USB scanners with vendor protocols install",
                "the vendor SANE driver (network scanning usually needs: sudo dnf install sane-airscan).",
            ]
            .join("\n")
            .into(),
        })
    }
}

/// Разбор вывода `airscan-discover`: ищем устройство с данным IP,
/// возвращаем (имя, полный URI вида `escl:http://IP:порт/eSCL`).
///
/// Формат строк: ``device `Имя' is at `URI'``; URI может быть на следующей
/// строке у некоторых версий утилиты.
fn discover_device_for_ip(text: &str, ip: &str) -> Option<(String, String)> {
    let lines: Vec<&str> = text.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        let Some(p) = line.find("device `") else { continue };
        let after = &line[p + 8..];
        // Формат airscan-discover: ``device `Имя' is at `URI'`` — и имя, и URI
        // открываются обратной кавычкой, закрываются апострофом. Терпим и оба
        // варианта обратной кавычки с обеих сторон.
        let Some(name_end) = after.find(['`', '\'']) else { continue };
        let name = after[..name_end].trim().to_string();
        if name.is_empty() {
            continue;
        }
        // URI в той же строке или на следующей.
        let mut rest = &after[name_end + 1..];
        if !rest.contains("is at `") {
            if let Some(next) = lines.get(i + 1) {
                if next.contains("is at `") {
                    rest = next;
                }
            }
        }
        let Some(at) = rest.find("is at `") else { continue };
        let uri_part = &rest[at + 7..];
        let Some(end) = uri_part.find(['`', '\'']) else { continue };
        let uri = uri_part[..end].trim_end_matches('.').trim().to_string();
        if uri.is_empty() {
            continue;
        }
        if uri.contains(ip) || line.contains(ip) {
            return Some((name, uri));
        }
    }
    None
}

/// HTTP-проба eSCL: GET /eSCL должен вернуть XML со ScannerCapabilities.
fn http_probe_escl(ip: IpAddr, port: u16) -> bool {
    use std::io::{Read, Write};
    let Ok(mut s) = TcpStream::connect_timeout(
        &std::net::SocketAddr::new(ip, port),
        Duration::from_millis(1500),
    ) else {
        return false;
    };
    let _ = s.set_read_timeout(Some(Duration::from_millis(1500)));
    let _ = s.set_write_timeout(Some(Duration::from_millis(1500)));
    let req = format!(
        "GET /eSCL HTTP/1.1\r\nHost: {ip}:{port}\r\nAccept: */*\r\nConnection: close\r\n\r\n"
    );
    if s.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = [0u8; 2048];
    let n = s.read(&mut buf).unwrap_or(0);
    if n == 0 {
        return false;
    }
    let text = String::from_utf8_lossy(&buf[..n]).to_lowercase();
    text.contains("scannercapabilities") || text.contains("<scan:")
}

/// Разбор имени устройства, добавленного вручную:
/// `manual|<proto>|<ip>|<port>|<alias>` или с полным URI шестым полем:
/// `manual|<proto>|<ip>|<port>|<alias>|<uri>`.
/// Возвращает (протокол, ip, порт, псевдоним, полный URI).
pub fn parse_manual(device: &str) -> Option<(String, String, String, String, Option<String>)> {
    let parts: Vec<&str> = device.split('|').collect();
    if parts.len() >= 5 && parts[0] == "manual" {
        let uri = parts.get(5).map(|s| s.to_string()).filter(|s| !s.trim().is_empty());
        Some((parts[1].into(), parts[2].into(), parts[3].into(), parts[4].into(), uri))
    } else {
        None
    }
}

/// Подсказка к ошибкам сетевого (airscan) устройства.
///
/// Старая подсказка безусловно советовала «установите sane-airscan» — это
/// вводило в заблуждение, когда пакет уже установлен, а ошибка возникала
/// из-за порта/протокола. Теперь смотрим на фактическое состояние системы.
fn manual_hint(device: &str, e: ScannerError) -> ScannerError {
    let is_manual = parse_manual(device).is_some();
    let is_airscan = device.starts_with("airscan:");
    if !is_manual && !is_airscan {
        return e;
    }
    // Подсказка уместна только для ошибок открытия/связи, а не для отмены
    // или проблем уже начатого сканирования.
    let text = e.to_string();
    let conn_issue = ["Invalid argument", "open of device", "Error during device I/O"]
        .iter()
        .any(|m| text.contains(m));
    if !conn_issue {
        return e;
    }

    let airscan_installed = sane_airscan_present();
    let mut hint = String::from("Подсказка: ");
    if !airscan_installed {
        hint.push_str(
            "для сетевого сканирования нужен пакет sane-airscan \
             (sudo dnf install sane-airscan). ",
        );
    } else {
        hint.push_str(
            "пакет sane-airscan установлен, но устройство не ответило на запрос \
             eSCL/WSD. Проверьте: 1) в веб-интерфейсе МФУ включено сканирование \
             по сети (eSCL/AirScan или WSD); 2) порт — у eSCL обычно 80 или 8080, \
             у WSD — 5357; 3) точный URI устройства выдаёт команда \
             «airscan-discover» — его можно указать в поле IP-адреса. ",
        );
    }
    hint.push_str(
        "/ Hint: the device did not respond on the eSCL/WSD URI. \
         Check that network scanning is enabled on the MFP, verify the port \
         (eSCL: 80/8080, WSD: 5357) and run airscan-discover for the exact URI.",
    );
    ScannerError::Other(format!("{e}\n{hint}"))
}

/// Установлен ли sane-airscan: ищем airscan-discover в PATH и бэкенд в каталогах SANE.
fn sane_airscan_present() -> bool {
    let path = std::env::var("PATH").unwrap_or_default();
    if path
        .split(':')
        .any(|d| std::path::Path::new(d).join("airscan-discover").exists())
    {
        return true;
    }
    [
        "/usr/lib/sane/libsane-airscan.so.1",
        "/usr/lib64/sane/libsane-airscan.so.1",
        "/usr/lib/x86_64-linux-gnu/sane/libsane-airscan.so.1",
    ]
    .iter()
    .any(|p| std::path::Path::new(p).exists())
}

/// TCP-проверка доступности ручного устройства перед запуском scanimage.
/// Возвращает рабочий (ip, порт): если указанный порт не отвечает, пробуем
/// типовые порты eSCL/WSD — так голый IP без порта всё равно заработает.
fn resolve_manual_endpoint(
    ip: &str,
    port: &str,
    proto: &str,
) -> std::result::Result<(String, String), ScannerError> {
    use std::sync::{Mutex, OnceLock};
    // Результат с кэшем на 10 минут: capabilities и scan оба вызывают эту
    // функцию — должны выбрать ОДИН И ТОТ ЖЕ порт (иначе имена опций из
    // capabilities не подойдут к скану), а перебор портов с eSCL-пробой
    // на каждом вызове стоил бы до 15–20 с на WSD-only устройстве.
    static CACHE: OnceLock<Mutex<std::collections::HashMap<String, (Instant, (String, String))>>> =
        OnceLock::new();
    let key = format!("{ip}|{port}|{proto}");
    if let Some(cell) = CACHE.get() {
        if let Ok(cache) = cell.lock() {
            if let Some((at, hit)) = cache.get(&key) {
                if at.elapsed() < Duration::from_secs(600) {
                    return Ok(hit.clone());
                }
            }
        }
    }

    let try_connect = |p: u16| -> bool {
        match ip.trim().parse::<IpAddr>() {
            Ok(a) => TcpStream::connect_timeout(
                &std::net::SocketAddr::new(a, p),
                Duration::from_millis(1500),
            )
            .is_ok(),
            Err(_) => false,
        }
    };

    let port_num: u16 = port.trim().parse().unwrap_or(8080);
    // Кандидаты: указанный порт первым, затем типовые порты сканеров.
    let mut candidates: Vec<u16> = vec![port_num];
    let typical: &[u16] = if proto == "wsd" {
        &[5357, 80, 8080, 443]
    } else {
        &[80, 8080, 9090, 443, 5357]
    };
    for p in typical {
        if !candidates.contains(p) {
            candidates.push(*p);
        }
    }
    // Живые по TCP (в порядке приоритета).
    let mut live: Vec<u16> = Vec::new();
    for p in candidates {
        if try_connect(p) && !live.contains(&p) {
            live.push(p);
        }
    }
    if live.is_empty() {
        return Err(ScannerError::Other(format!(
            "Сканер не отвечает на {ip}:{port_num} (проверены и типовые порты). \
             Проверьте IP-адрес, что МФУ включено и в его веб-интерфейсе включено \
             сетевое сканирование eSCL/AirScan или WSD. / \
             Scanner does not respond at {ip}:{port_num}. Check the IP address, \
             that the MFP is on and network scanning (eSCL/AirScan or WSD) is \
             enabled in its web interface."
        )));
    }
    if live[0] != port_num {
        log::warn!("порт {port_num} на {ip} не отвечает, используется {}", live[0]);
    }
    // TCP отвечает и веб-интерфейс МФУ — но скан по нему не работает.
    // Среди живых портов предпочитаем тот, где реально отвечает eSCL.
    let mut resolved = (ip.to_string(), live[0].to_string());
    if let Ok(addr) = ip.trim().parse::<IpAddr>() {
        for p in &live {
            if http_probe_escl(addr, *p) {
                if *p != live[0] {
                    log::warn!(
                        "eSCL подтвердился на порту {} вместо {} (веб-интерфейс?)",
                        p,
                        live[0]
                    );
                }
                resolved = (ip.to_string(), p.to_string());
                break;
            }
        }
    }
    if let Some(cell) = CACHE.get() {
        if let Ok(mut cache) = cell.lock() {
            cache.insert(key, (Instant::now(), resolved.clone()));
        }
    }
    Ok(resolved)
}

/// Точный URI устройства по IP из airscan-discover, с кэшем на 10 минут.
/// Нужен для МФУ, чей eSCL живёт на нестандартном порту/пути (Ricoh, Pantum):
/// голый «escl:http://ip:порт» драйвер может не открыть, а полный URI из
/// discovery — открывает. Запускается только для ручных устройств без URI.
fn discover_uri_cached(ip: &str) -> Option<String> {
    use std::sync::{Mutex, OnceLock};
    // OnceLock, а не LazyLock: MSRV 1.75.
    static CACHE: OnceLock<Mutex<std::collections::HashMap<String, (Instant, Option<String>)>>> =
        OnceLock::new();
    let cache_cell = CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()));

    if let Ok(cache) = cache_cell.lock() {
        if let Some((at, hit)) = cache.get(ip) {
            if at.elapsed() < Duration::from_secs(600) {
                return hit.clone();
            }
        }
    }

    let discovered = (|| {
        let out = Command::new("airscan-discover").output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let (name, uri) = discover_device_for_ip(&text, ip)?;
        log::info!("airscan-discover нашёл {name}: {uri}");
        Some(uri)
    })();

    if let Ok(mut cache) = cache_cell.lock() {
        cache.insert(ip.to_string(), (Instant::now(), discovered.clone()));
    }
    discovered
}

/// Нормализация URI к виду, который ждёт sane-airscan:
/// «escl:http://…» / «wsd:http://…» (принимаются и голые http(s)://, и «IP:порт»).
pub fn normalize_airscan_uri(u: &str, proto: &str) -> String {
    let u = u.trim().to_string();
    let scheme = if proto == "wsd" { "wsd" } else { "escl" };
    if let Some(rest) = u.strip_prefix("http://") {
        format!("{scheme}:http://{rest}")
    } else if let Some(rest) = u.strip_prefix("https://") {
        format!("{scheme}:https://{rest}")
    } else if u.starts_with("escl:") || u.starts_with("wsd:") {
        u
    } else {
        format!("{scheme}:http://{u}")
    }
}

/// Кэш «рабочего URI» ручного устройства: проба возможностей и скан по
/// очереди пробуют кандидатов (каждая неудачная проба до 30 с), и без кэша
/// один и тот же плохой URI перебирался бы дважды за задание — до первой
/// страницы уходила минута с пустым прогрессом. Запоминаем URI, который
/// реально открылся, и ставим его первым в списке кандидатов.
fn good_uri_cache() -> &'static std::sync::Mutex<
    std::collections::HashMap<String, (Instant, String)>,
> {
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<std::collections::HashMap<String, (Instant, String)>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

fn remember_good_uri(proto: &str, ip: &str, uri: &str) {
    let key = format!("{proto}|{ip}");
    if let Ok(mut cache) = good_uri_cache().lock() {
        cache.insert(key, (Instant::now(), uri.to_string()));
    }
}

fn preferred_good_uri(proto: &str, ip: &str) -> Option<String> {
    let key = format!("{proto}|{ip}");
    let cache = good_uri_cache().lock().ok()?;
    let (at, uri) = cache.get(&key)?;
    if at.elapsed() < Duration::from_secs(600) {
        Some(uri.clone())
    } else {
        None
    }
}

/// Кандидаты URI ручного устройства в порядке приоритета:
/// 1) рабочий из кэша (открылся в прошлой пробе — не перебираем заново);
/// 2) пользовательский (из проверки подключения / вставленный из airscan-discover);
/// 3) найденный airscan-discover (нестандартный порт/путь eSCL Ricoh/Pantum);
/// 4) синтез «escl:http://ip:порт»;
/// 5) синтез «wsd:http://ip:5357» — МФУ, у которых сканирование только в WSD.
/// Перебор чинит сценарий «добавился по IP, проверку прошёл (отвечает
/// веб-интерфейс), но скан не идёт»: один угаданный URI открывался не всегда.
pub fn manual_uris(
    proto: &str,
    ip: &str,
    port: &str,
    user_uri: Option<&str>,
) -> Vec<String> {
    let mut uris: Vec<String> = Vec::new();
    let push = |u: String, uris: &mut Vec<String>| {
        let u = u.trim().to_string();
        if !u.is_empty() && !uris.contains(&u) {
            uris.push(u);
        }
    };
    if let Some(good) = preferred_good_uri(proto, ip) {
        push(good, &mut uris);
    }
    if let Some(u) = user_uri {
        push(normalize_airscan_uri(u, proto), &mut uris);
    }
    if let Some(d) = discover_uri_cached(ip) {
        push(normalize_airscan_uri(&d, proto), &mut uris);
    }
    push(format!("escl:http://{ip}:{port}"), &mut uris);
    push(format!("wsd:http://{ip}:5357"), &mut uris);
    uris.truncate(4);
    uris
}

/// Конфиги для каждого варианта URI: (SANE_CONFIG_DIR, имя для scanimage).
/// Каталог уникален для URI: параллельная capabilities-проба не должна
/// подменять airscan.conf устройства, которое сейчас сканируется.
pub fn manual_configs(
    alias: &str,
    uris: &[String],
) -> Result<Vec<(PathBuf, String)>> {
    let safe_alias: String = alias.replace('"', "'").replace('|', " ");
    let mut out = Vec::with_capacity(uris.len());
    for uri in uris {
        let dir = crate::config::tmp_scan_dir().join(format!(
            "sane-cfg-{}",
            crate::device::short_id(&format!("{safe_alias}|{uri}"))
        ));
        write_airscan_config(&dir, &safe_alias, uri)?;
        out.push((dir, format!("airscan:{safe_alias}")));
    }
    Ok(out)
}

/// Записать временный airscan.conf/dll.conf в каталог конфигурации.
fn write_airscan_config(dir: &Path, safe_alias: &str, uri: &str) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join("dll.conf"), "airscan\n")?;
    let conf = format!("device \"{safe_alias}\" {{\n    uri = \"{uri}\"\n}}\n");
    std::fs::write(dir.join("airscan.conf"), conf)?;
    Ok(())
}

/// Временный SANE_CONFIG_DIR для устройства по IP — пользователю не нужно
/// править /etc/sane.d/airscan.conf. Возвращает (каталог, имя для scanimage).
pub fn prepare_manual_config(
    proto: &str,
    ip: &str,
    port: &str,
    alias: &str,
    full_uri: Option<&str>,
) -> Result<(PathBuf, String)> {
    let safe_alias: String = alias.replace('"', "'").replace('|', " ");
    let dir = crate::config::tmp_scan_dir()
        .join(format!("sane-cfg-{}", crate::device::short_id(&safe_alias)));
    let uri = match full_uri {
        Some(u) => normalize_airscan_uri(u, proto),
        None => {
            let scheme = if proto == "wsd" { "wsd" } else { "escl" };
            format!("{scheme}:http://{ip}:{port}")
        }
    };
    write_airscan_config(&dir, &safe_alias, &uri)?;
    Ok((dir, format!("airscan:{safe_alias}")))
}

/// Одноразовый запуск с чтением stdout (для --help с кастомным окружением).
/// stdout/stderr читаются параллельно: большой --help (>64 КБ) иначе
/// блокирует дочерний процесс на пайпе до самого таймаута.
fn run_capture(mut cmd: Command, timeout: Duration) -> Result<(String, String, Option<i32>)> {
    let mut child = cmd.spawn().map_err(|e| ScannerError::Spawn(e.to_string()))?;
    let stdout = child.stdout.take();
    let so = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(so) = stdout {
            let _ = BufReader::new(so).read_to_string(&mut s);
        }
        s
    });
    let stderr = child.stderr.take();
    let se = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(se) = stderr {
            let _ = BufReader::new(se).read_to_string(&mut s);
        }
        s
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                let out = so.join().unwrap_or_default();
                let errout = se.join().unwrap_or_default();
                return Ok((out, errout, st.code()));
            }
            Ok(None) => {
                if Instant::now() > deadline {
                    let _ = child.kill();
                    // Обязательно жнём: без wait() процесс остаётся зомби
                    // и копится при каждом таймауте.
                    let _ = child.wait();
                    let _ = so.join();
                    let _ = se.join();
                    return Err(ScannerError::Timeout);
                }
            }
            Err(e) => {
                let _ = so.join();
                let _ = se.join();
                return Err(ScannerError::Io(e));
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Файлы страниц пакетного скана в каталоге задания (page-*.tiff по возрастанию).
pub fn collect_batch_files(out_dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(out_dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| n.starts_with("page-") && n.ends_with(".tiff"))
                        .unwrap_or(false)
                })
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    files
}

/// Разбор вывода `scanimage -L`.
pub fn parse_device_list(stdout: &str) -> Vec<ScannerDevice> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let line = line.trim_start();
        let Some(rest) = line.strip_prefix("device `") else { continue };
        let Some((name, desc)) = rest.split_once("' is a ") else { continue };
        let desc = desc.trim().trim_end_matches('.').to_string();
        let human = desc
            .trim_end_matches(" scanner")
            .trim_end_matches(" multi-function peripheral")
            .trim_end_matches(" virtual device")
            .trim()
            .to_string();
        let human = if human.is_empty() { name.to_string() } else { human };

        let mut words = human.split_whitespace();
        let first = words.next().unwrap_or("").to_string();
        let (vendor, display) = match KNOWN_VENDORS.iter().find(|v| v.eq_ignore_ascii_case(&first)) {
            Some(canonical) => {
                // "CANON Canon PIXMA MP610" -> vendor Canon, имя без дубля производителя.
                let second = human.split_whitespace().nth(1).unwrap_or("");
                let display = if second.eq_ignore_ascii_case(&first) {
                    human[first.len()..].trim().to_string()
                } else {
                    human.clone()
                };
                (Some((*canonical).to_string()), display)
            }
            None => (None, human.clone()),
        };
        let display = if display.is_empty() { human.clone() } else { display };
        out.push(ScannerDevice::from_sane_string(name, vendor, Some(display)));
    }
    out
}

/// Разбор вывода `scanimage --help -d DEVICE`.
pub fn parse_capabilities(text: &str) -> DeviceCapabilities {
    let mut caps = DeviceCapabilities::default();

    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("--mode") {
            let values = parse_pipe_values(rest);
            if !values.is_empty() {
                // Параллельно каноническим режимам храним сырые значения:
                // scan() подставит их в --mode.
                let mut modes = Vec::new();
                let mut names = Vec::new();
                for v in &values {
                    if let Some(m) = map_mode(v) {
                        if !modes.contains(&m) {
                            modes.push(m);
                            names.push(v.clone());
                        }
                    }
                }
                if modes.is_empty() {
                    modes = ScanMode::all().to_vec();
                }
                caps.modes = modes;
                caps.mode_names = names;
            }
        } else if let Some(rest) = line.strip_prefix("--resolution") {
            caps.resolutions = parse_resolution(rest);
        } else if let Some(rest) = line.strip_prefix("--source") {
            let values = parse_pipe_values(rest);
            let mut sources = Vec::new();
            let mut names = Vec::new();
            for v in &values {
                if let Some(s) = crate::options::ScanSource::from_scanimage_name(v) {
                    if !sources.contains(&s) {
                        sources.push(s);
                        names.push(v.clone());
                    }
                }
            }
            caps.sources = sources;
            caps.source_names = names;
        }
    }

    if caps.modes.is_empty() {
        caps.modes = ScanMode::all().to_vec();
    }
    if caps.sources.is_empty() {
        caps.sources = vec![crate::options::ScanSource::Flatbed];
    }
    caps
}

/// Значения вида "Color|Gray|Lineart [Color]" -> ["Color", "Gray", "Lineart"].
fn parse_pipe_values(after_flag: &str) -> Vec<String> {
    let s = after_flag.trim();
    let s = s.split("[").next().unwrap_or(s).trim();
    if !s.contains('|') {
        return Vec::new();
    }
    s.split('|').map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect()
}

/// Разбор "75..600dpi (in steps of 1) [300]" или "75|150|300|600dpi".
fn parse_resolution(after_flag: &str) -> Vec<u32> {
    let s = after_flag.trim().split('[').next().unwrap_or("").trim();
    let first = s
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_end_matches("dpi")
        .trim()
        .to_string();
    let standard = [75u32, 150, 200, 300, 600];

    if let Some((lo, hi)) = first.split_once("..") {
        if let (Ok(lo), Ok(hi)) = (lo.trim().parse::<u32>(), hi.trim().parse::<u32>()) {
            let mut v: Vec<u32> = standard.into_iter().filter(|r| *r >= lo && *r <= hi).collect();
            if v.is_empty() {
                v.push(lo);
            }
            if *v.last().unwrap() != hi && hi <= 1200 {
                v.push(hi);
            }
            return v;
        }
        return Vec::new();
    }
    if first.contains('|') {
        return first
            .split('|')
            .filter_map(|p| p.trim().trim_end_matches("dpi").trim().parse::<u32>().ok())
            .collect();
    }
    Vec::new()
}

fn map_mode(s: &str) -> Option<ScanMode> {
    let l = s.to_lowercase();
    if l.contains("color") || l.contains("colour") {
        Some(ScanMode::Color)
    } else if l.contains("gray") || l.contains("grey") {
        Some(ScanMode::Gray)
    } else if l.contains("line") || l.contains("binary") || l.contains("black") || l.contains("mono") {
        Some(ScanMode::Lineart)
    } else {
        None
    }
}

#[allow(dead_code)] // заменён параллельными векторами в parse_capabilities
fn dedup(v: Vec<crate::options::ScanSource>) -> Vec<crate::options::ScanSource> {
    let mut out: Vec<crate::options::ScanSource> = Vec::new();
    for s in v {
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Разбор вывода airscan-discover: имя и URI по IP.
    #[test]
    fn discover_parses_name_and_uri() {
        let text = concat!(
            "support for eSCL is not installed\n",
            "[devices]\n",
            "  device `Демид' is at `escl:http://192.168.1.50:80/eSCL'\n",
            "  device `Other' is at `wsd:http://10.0.0.1:5357'\n",
        );
        let (name, uri) = discover_device_for_ip(text, "192.168.1.50").unwrap();
        assert_eq!(name, "Демид");
        assert_eq!(uri, "escl:http://192.168.1.50:80/eSCL");
        let (name, uri) = discover_device_for_ip(text, "10.0.0.1").unwrap();
        assert_eq!(name, "Other");
        assert_eq!(uri, "wsd:http://10.0.0.1:5357");
        assert!(discover_device_for_ip(text, "172.16.0.9").is_none());
    }

    /// URI на следующей строке (вариант формата некоторых версий).
    #[test]
    fn discover_uri_on_next_line() {
        let text = "device `HP MFP'\n  is at `escl:http://192.168.0.10:8080/eSCL'\n";
        let (name, uri) = discover_device_for_ip(text, "192.168.0.10").unwrap();
        assert_eq!(name, "HP MFP");
        assert_eq!(uri, "escl:http://192.168.0.10:8080/eSCL");
    }

    /// Ручное устройство: 5 или 6 полей, URI опционален.
    #[test]
    fn parse_manual_with_and_without_uri() {
        let (p, ip, port, alias, uri) =
            parse_manual("manual|escl|192.168.1.5|8080|Office").unwrap();
        assert_eq!((p.as_str(), ip.as_str(), port.as_str(), alias.as_str()), ("escl", "192.168.1.5", "8080", "Office"));
        assert!(uri.is_none());

        let (_, _, _, _, uri) =
            parse_manual("manual|escl|192.168.1.5|8080|Демид|escl:http://192.168.1.5:80/eSCL").unwrap();
        assert_eq!(uri.as_deref(), Some("escl:http://192.168.1.5:80/eSCL"));

        assert!(parse_manual("airscan:Демид").is_none());
    }

    /// Подготовка конфига: URI сохраняется дословно, синтез — с портом.
    #[test]
    fn prepare_manual_config_uses_uri() {
        let dir = std::env::temp_dir().join(format!("sane-cfg-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (cfg, name) = prepare_manual_config(
            "escl",
            "192.168.1.5",
            "8080",
            "Демид",
            Some("escl:http://192.168.1.5:80/eSCL"),
        )
        .unwrap();
        assert_eq!(name, "airscan:Демид");
        let conf = std::fs::read_to_string(cfg.join("airscan.conf")).unwrap();
        assert!(conf.contains("uri = \"escl:http://192.168.1.5:80/eSCL\""), "conf: {conf}");
        assert!(conf.contains("device \"Демид\""));
        assert!(std::fs::read_to_string(cfg.join("dll.conf")).unwrap().contains("airscan"));
        let _ = std::fs::remove_dir_all(&dir);

        // Без URI — синтез из IP и порта.
        let (cfg, _) = prepare_manual_config("wsd", "10.0.0.2", "5357", "M", None).unwrap();
        let conf = std::fs::read_to_string(cfg.join("airscan.conf")).unwrap();
        assert!(conf.contains("wsd:http://10.0.0.2:5357"), "conf: {conf}");
        let _ = std::fs::remove_dir_all(&cfg);
    }

    /// Нормализация URI: схемы airscan, голый http(s):// и «IP:порт».
    #[test]
    fn normalize_airscan_uri_variants() {
        assert_eq!(
            normalize_airscan_uri("escl:http://1.2.3.4:80/eSCL", "escl"),
            "escl:http://1.2.3.4:80/eSCL"
        );
        assert_eq!(
            normalize_airscan_uri("http://1.2.3.4:80/eSCL", "wsd"),
            "wsd:http://1.2.3.4:80/eSCL"
        );
        assert_eq!(
            normalize_airscan_uri("192.168.1.5:8080", "escl"),
            "escl:http://192.168.1.5:8080"
        );
        assert_eq!(normalize_airscan_uri("https://1.2.3.4", "escl"), "escl:https://1.2.3.4");
        assert_eq!(
            normalize_airscan_uri(" wsd:http://1.2.3.4:5357 ", "escl"),
            "wsd:http://1.2.3.4:5357"
        );
    }

    /// Кандидаты URI: пользовательский первым, без дублей, WSD-фолбэк в конце.
    /// (airscan-discover в тестовой среде отсутствует — второй пункт пуст.)
    #[test]
    fn manual_uris_dedup_and_fallback() {
        let uris = manual_uris("escl", "10.0.0.9", "8080", None);
        assert_eq!(uris[0], "escl:http://10.0.0.9:8080");
        assert_eq!(uris[1], "wsd:http://10.0.0.9:5357");

        // Пользовательский URI совпадает с синтезированным — дубля нет.
        let uris = manual_uris("escl", "10.0.0.9", "8080", Some("escl:http://10.0.0.9:8080"));
        assert_eq!(uris, vec![
            "escl:http://10.0.0.9:8080".to_string(),
            "wsd:http://10.0.0.9:5357".to_string(),
        ]);

        // Уникальный URI пользователя идёт первым.
        let uris = manual_uris("escl", "10.0.0.9", "8080", Some("escl:http://10.0.0.9:9090/eSCL"));
        assert_eq!(uris[0], "escl:http://10.0.0.9:9090/eSCL");
    }

    /// Кэш рабочего URI: URI, который открылся в прошлой пробе (например,
    /// WSD у МФУ, чей eSCL не отвечает), ставится первым — задание не тратит
    /// до 30 с на повторную пробу заведомо мёртвого кандидата.
    #[test]
    fn good_uri_cache_orders_cached_uri_first() {
        // Свой ip, чтобы не пересекаться с другими тестами (кэш глобальный).
        let ip = "10.0.0.77";
        remember_good_uri("escl", ip, "wsd:http://10.0.0.77:5357");
        let uris = manual_uris("escl", ip, "8080", Some("escl:http://10.0.0.77:8080"));
        assert_eq!(
            uris[0], "wsd:http://10.0.0.77:5357",
            "рабочий URI из кэша — первым"
        );
        assert_eq!(uris[1], "escl:http://10.0.0.77:8080", "пользовательский — вторым");
        // Синтез eSCL совпадает с пользовательским, а WSD — с кэшированным:
        // дедуп схлопывает список до двух кандидатов.
        assert_eq!(uris.len(), 2);
    }

    /// open_rejected: ошибки открытия устройства, но не ошибки сканирования.
    #[test]
    fn open_rejected_matches_open_errors_only() {
        assert!(ScanimageBackend::open_rejected(
            "scanimage: open of device airscan:X failed: Invalid argument"
        ));
        assert!(ScanimageBackend::open_rejected("Failed to open the device"));
        assert!(ScanimageBackend::open_rejected("no SANE devices found"));
        assert!(!ScanimageBackend::open_rejected(
            "sane_start: Document feeder out of documents"
        ));
        assert!(!ScanimageBackend::open_rejected("scanimage: unrecognized option '--y'"));
    }
}
/// Интеграционные тесты пакетного скана с подменой scanimage (SCANIMAGE_BIN).
/// Фейковый скрипт эмулирует поведение реального scanimage: --help отвечает
/// пустотой (устройство «открылось»), пакет пишет page-NNNN.tiff из шаблона.
/// Общий мьютекс: SCANIMAGE_BIN и FAKE_* — переменные процесса, тесты
/// не должны их перетирать друг у друга.
#[cfg(all(test, unix))]
mod batch_tests {
    use super::*;
    use std::sync::Mutex;

    static SCAN_ENV: Mutex<()> = Mutex::new(());

    /// Написать фейковый scanimage: лог вызовов в $FAKE_LOG, количество
    /// страниц за вызов $FAKE_PAGES из шаблона $FAKE_TEMPLATE. Нумерация
    /// продолжается с --batch-start, как у настоящего scanimage. Ошибка
    /// $FAKE_ERR уходит в stderr с ненулевым кодом возврата. Опции
    /// сценария: $FAKE_ERR_FIRST — ошибка только на первом вызове;
    /// $FAKE_EMPTY_ON_2ND — начиная со второго вызова страниц не писать,
    /// завершать ошибкой «податчик пуст»; счётчик вызовов в $FAKE_COUNT.
    fn fake_scanimage(dir: &Path) -> PathBuf {
        let script = dir.join("scanimage");
        std::fs::write(
            &script,
            r#"#!/bin/sh
echo "$@" >> "$FAKE_LOG"
case "$*" in
  *--help*) exit 0 ;;
esac
start=1
for a in "$@"; do
  case "$a" in
    --batch-start=*) start="${a#--batch-start=}" ;;
  esac
done
# Одиночный кадр (постраничный добор, без --batch): $FAKE_SINGLE первых
# запусков дают кадр в stdout, дальше — ошибка $FAKE_SINGLE_ERR.
# Счётчик отдельно ($FAKE_SINGLE_COUNT), чтобы не ломать счёт пакетов.
if ! echo "$@" | grep -q -- "--batch"; then
  n=$(cat "$FAKE_SINGLE_COUNT" 2>/dev/null || echo 0)
  n=$((n+1))
  echo "$n" > "$FAKE_SINGLE_COUNT"
  if [ "$n" -le "${FAKE_SINGLE:-0}" ]; then
    cat "$FAKE_TEMPLATE"
    exit 0
  fi
  echo "scanimage: ${FAKE_SINGLE_ERR:-}" >&2
  exit 1
fi
cnt=0
if [ -f "$FAKE_COUNT" ]; then cnt=$(cat "$FAKE_COUNT"); fi
cnt=$((cnt+1))
echo "$cnt" > "$FAKE_COUNT"
if [ -n "$FAKE_NO_BATCH_START" ]; then
  for a in "$@"; do
    case "$a" in
      --batch-start=*)
        echo "scanimage: unrecognized option '--batch-start'" >&2
        exit 1
        ;;
    esac
  done
fi
if [ -n "$FAKE_EMPTY_ON_2ND" ] && [ "$cnt" -ge 2 ]; then
  echo "scanimage: Document feeder out of documents" >&2
  exit 1
fi
EMPTY_ON="${FAKE_EMPTY_ON:-0}"
if [ "$EMPTY_ON" -ge 1 ] && [ "$cnt" -ge "$EMPTY_ON" ]; then
  echo "scanimage: Document feeder out of documents" >&2
  exit 1
fi
i=$start
end=$((start + FAKE_PAGES - 1))
while [ "$i" -le "$end" ]; do
  cp "$FAKE_TEMPLATE" "$(printf 'page-%04d.tiff' "$i")"
  i=$((i+1))
done
# Обрыв посреди кадра: следующая страница записана НЕ целиком (эмуляция
# убитого посреди страницы пакета) — только если $FAKE_TRUNCATE_ON >= cnt.
if [ -n "$FAKE_TRUNCATE_ON" ] && [ "$cnt" -le "$FAKE_TRUNCATE_ON" ]; then
  head -c 40 "$FAKE_TEMPLATE" > "$(printf 'page-%04d.tiff' "$((end + 1))")"
fi
if [ -n "$FAKE_ERR" ]; then
  if [ -z "$FAKE_ERR_FIRST" ] || [ "$cnt" -le 1 ]; then
    echo "scanimage: $FAKE_ERR" >&2
    exit 1
  fi
fi
exit 0
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        script
    }

    fn template(dir: &Path) -> PathBuf {
        let path = dir.join("template.tiff");
        crate::imageproc::save(&image::DynamicImage::new_rgb8(40, 50), &path, 95).unwrap();
        path
    }

    fn set_env(key: &str, val: &str) {
        // В тестах Rust 1.75+ set_var небезопасен только в 2024-редакции.
        std::env::set_var(key, val);
    }

    fn run_batch(
        script: &Path,
        out_dir: &Path,
        pages: u32,
        err: &str,
    ) -> (
        Result<Vec<PathBuf>>,
        Vec<String>,
        usize, // вызовов scanimage (без --help)
    ) {
        set_env("SCANIMAGE_BIN", script.to_string_lossy().as_ref());
        set_env("FAKE_PAGES", &pages.to_string());
        set_env("FAKE_ERR", err);
        let count = out_dir.parent().unwrap().join("fake-count.txt");
        let _ = std::fs::remove_file(&count);
        set_env("FAKE_COUNT", count.to_string_lossy().as_ref());
        let log = out_dir.parent().unwrap().join("invocations.log");
        let _ = std::fs::remove_file(&log);
        set_env("FAKE_LOG", log.to_string_lossy().as_ref());

        let backend = ScanimageBackend::new();
        let opts = crate::options::ScanOptions {
            resolution: 300,
            mode: crate::options::ScanMode::Color,
            source: crate::options::ScanSource::Adf,
            format: crate::options::PageFormat::A4,
        };
        let done = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = done.clone();
        let progress = move |p: ScanProgress| {
            if let ScanProgress::PageDone(n, path) = p {
                sink.lock().unwrap().push((n, path));
            }
        };
        let result = backend.scan("test-device", &opts, out_dir, &progress);

        let invocations = std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.contains("--help"))
            .count();
        let events = done.lock().unwrap().clone();
        let _ = std::env::remove_var("FAKE_ERR");
        (
            result,
            events
                .into_iter()
                .map(|(_, p)| p.display().to_string())
                .collect(),
            invocations,
        )
    }

    fn fresh_dir(tag: &str) -> (PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!("scan-batch-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let script_dir = base.join("bin");
        let out_dir = base.join("job");
        std::fs::create_dir_all(&script_dir).unwrap();
        std::fs::create_dir_all(&out_dir).unwrap();
        (script_dir, out_dir)
    }

    /// Здоровое устройство: все страницы пакета возвращаются, по каждой —
    /// PageDone.
    #[test]
    fn batch_scan_collects_all_pages() {
        let _g = SCAN_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (script_dir, out_dir) = fresh_dir("ok");
        let script = fake_scanimage(&script_dir);
        let tpl = template(&script_dir);
        set_env("FAKE_TEMPLATE", tpl.to_string_lossy().as_ref());
        // Здоровое устройство: второй прогон (проверка «податчик пуст»)
        // отвечает «податчик пуст» без новых страниц — задание завершено.
        set_env("FAKE_EMPTY_ON", "2");

        let (result, events, invocations) = run_batch(&script, &out_dir, 3, "");
        let files = result.expect("скан должен завершиться успехом");
        assert_eq!(files.len(), 3, "все три страницы пакета");
        assert_eq!(events.len(), 3, "PageDone на каждую страницу: {events:?}");
        assert_eq!(invocations, 2, "пакет + проверка податчика: {invocations}");
        let _ = std::env::remove_var("FAKE_EMPTY_ON");
        let _ = std::fs::remove_dir_all(out_dir.parent().unwrap());
    }

    /// РЕГРЕССИОННЫЙ ТЕСТ ДОКАЧКИ: сбой драйвера в середине пакета
    /// («Error during device I/O» на третьей странице — реальное поведение
    /// sane-airscan у части МФУ Ricoh/Pantum). Раньше задание падало,
    /// и в документе оставались только страницы до сбоя. Теперь остаток
    /// стопа докачивается продолжением нумерации (--batch-start): пакет
    /// завершается успехом со ВСЕМИ страницами, если после сбоя податчик
    /// опустел (рекурсивный сбой «податчик пуст» при 0 новых страниц).
    #[test]
    fn mid_batch_error_resumes_until_feeder_empty() {
        let _g = SCAN_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (script_dir, out_dir) = fresh_dir("resume-empty");
        let script = fake_scanimage(&script_dir);
        let tpl = template(&script_dir);
        set_env("FAKE_TEMPLATE", tpl.to_string_lossy().as_ref());
        set_env("FAKE_COUNT", out_dir.parent().unwrap().join("count").to_string_lossy().as_ref());
        set_env("FAKE_EMPTY_ON_2ND", "1");

        // Первый вызов: 2 страницы, потом сбой I/O; второй вызов (докачка):
        // ни одной страницы, «податчик пуст» — пакет завершается успехом.
        let (result, events, invocations) =
            run_batch(&script, &out_dir, 2, "sane_read: Error during device I/O");
        let files = result.expect("докачка завершает пакет успехом");
        assert_eq!(files.len(), 2, "обе страницы на месте: {files:?}");
        assert_eq!(events.len(), 2, "PageDone на каждую страницу");
        assert_eq!(invocations, 2, "одна докачка: {invocations}");
        let _ = std::env::remove_var("FAKE_EMPTY_ON_2ND");
        let _ = std::env::remove_var("FAKE_COUNT");
        let _ = std::fs::remove_dir_all(out_dir.parent().unwrap());
    }

    /// ДОКАЧКА ДО ПОЛНОГО ПАКЕТА: первый вызов падает после 2 страниц
    /// («Error during device I/O»), продолжение нумерации (--batch-start=3)
    /// дописывает остальное и завершается кодом 0 — итог 4 страницы.
    #[test]
    fn mid_batch_error_resumes_to_full_batch() {
        let _g = SCAN_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (script_dir, out_dir) = fresh_dir("resume-full");
        let script = fake_scanimage(&script_dir);
        let tpl = template(&script_dir);
        set_env("FAKE_TEMPLATE", tpl.to_string_lossy().as_ref());
        set_env("FAKE_COUNT", out_dir.parent().unwrap().join("count").to_string_lossy().as_ref());
        set_env("FAKE_ERR_FIRST", "1");
        // После успешной докачки следующий прогон отвечает «податчик пуст».
        set_env("FAKE_EMPTY_ON", "3");

        let (result, events, invocations) =
            run_batch(&script, &out_dir, 2, "sane_read: Error during device I/O");
        let files = result.expect("докачка собирает полный пакет");
        assert_eq!(files.len(), 4, "все страницы, включая докачанные: {files:?}");
        assert_eq!(events.len(), 4, "PageDone на каждую страницу, без дублей");
        assert_eq!(
            invocations, 3,
            "пакет + докачка + проверка податчика: {invocations}"
        );
        let _ = std::env::remove_var("FAKE_ERR_FIRST");
        let _ = std::env::remove_var("FAKE_EMPTY_ON");
        let _ = std::env::remove_var("FAKE_COUNT");
        let _ = std::fs::remove_dir_all(out_dir.parent().unwrap());
    }

    /// ПРЕДЕЛ ДОКАЧКИ: если каждая попытка падает «Invalid argument» после
    /// одной страницы, после MAX_RESUMES докачек задание завершается
    /// ошибкой, а записанные страницы сохраняются.
    #[test]
    fn resume_gives_up_after_cap_keeping_pages() {
        let _g = SCAN_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (script_dir, out_dir) = fresh_dir("resume-cap");
        let script = fake_scanimage(&script_dir);
        let tpl = template(&script_dir);
        set_env("FAKE_TEMPLATE", tpl.to_string_lossy().as_ref());
        set_env("FAKE_COUNT", out_dir.parent().unwrap().join("count").to_string_lossy().as_ref());

        // Каждая попытка пишет ровно 1 страницу и падает «Invalid argument»:
        // 1 исходная + 4 докачки (MAX_RESUMES) = 5 вызовов, 5 страниц.
        let (result, events, invocations) =
            run_batch(&script, &out_dir, 1, "sane_read: Invalid argument");
        assert!(result.is_err(), "пакет, который вечно падает, не маскируем успехом");
        assert_eq!(events.len(), 5, "каждая записанная страница дошла как PageDone");
        assert_eq!(
            invocations, 6,
            "исходная попытка + 4 докачки + 1 безуспешный одиночный добор: {invocations}"
        );
        assert!(out_dir.join("page-0001.tiff").exists(), "страницы сохранены");
        assert!(
            !out_dir.join("page-0006.tiff").exists(),
            "пустой кадр одиночного добора удалён"
        );
        let _ = std::env::remove_var("FAKE_COUNT");
        let _ = std::fs::remove_dir_all(out_dir.parent().unwrap());
    }

    /// ПОСЛЕДНИЙ РУБЕЖЬ ПОСТРАНИЧНОГО ДОБОРА: драйвер рвёт пакет на КАЖДОМ
    /// листе (1 страница за попытку), лимит докачек (MAX_RESUMES=4) исчерпан
    /// после 5 страниц — остаток стопа добирается одиночными запусками
    /// scanimage до «податчик пуст».
    #[test]
    fn resume_cap_then_per_page_fallback_completes_stack() {
        let _g = SCAN_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (script_dir, out_dir) = fresh_dir("fallback-stack");
        let script = fake_scanimage(&script_dir);
        let tpl = template(&script_dir);
        set_env("FAKE_TEMPLATE", tpl.to_string_lossy().as_ref());
        set_env(
            "FAKE_COUNT",
            out_dir
                .parent()
                .unwrap()
                .join("count")
                .to_string_lossy()
                .as_ref(),
        );
        let count = out_dir.parent().unwrap().join("single-count");
        let _ = std::fs::remove_file(&count);
        set_env("FAKE_SINGLE_COUNT", count.to_string_lossy().as_ref());
        // Одиночный режим: 3 страницы, затем «податчик пуст».
        set_env("FAKE_SINGLE", "3");
        set_env(
            "FAKE_SINGLE_ERR",
            "sane_read: Document feeder out of documents",
        );

        // Каждая пакетная попытка пишет 1 страницу и падает «Error during
        // device I/O»: 1 исходная + 4 докачки = 5 страниц, дальше добор
        // одиночными запусками даёт ещё 3 → всего 8.
        let (result, events, invocations) = run_batch(
            &script,
            &out_dir,
            1,
            "sane_read: Error during device I/O",
        );
        let files = result.expect("постраничный добор должен собрать весь стоп");
        assert_eq!(
            files.len(),
            8,
            "5 страниц пакета/докачки + 3 из одиночных запусков"
        );
        assert_eq!(events.len(), 8, "PageDone по каждой странице");
        assert!(out_dir.join("page-0006.tiff").exists(), "страница добора 6");
        assert!(out_dir.join("page-0008.tiff").exists(), "страница добора 8");
        // 5 пакетных попыток + 4 одиночных (3 удачных + 1 «податчик пуст»).
        assert_eq!(invocations, 9, "5 пакетов + 4 одиночных: {invocations}");

        let _ = std::env::remove_var("FAKE_COUNT");
        let _ = std::env::remove_var("FAKE_SINGLE_COUNT");
        let _ = std::env::remove_var("FAKE_SINGLE");
        let _ = std::env::remove_var("FAKE_SINGLE_ERR");
        let _ = std::fs::remove_dir_all(out_dir.parent().unwrap());
    }

    /// Обрыв посреди кадра оставляет частично записанную страницу: она не
    /// должна ни попасть в документ, ни сдвинуть нумерацию докачки.
    /// Битая «хвостовая» страница удаляется, докачка переписывает её заново.
    #[test]
    fn truncated_tail_is_dropped_and_rewritten() {
        let _g = SCAN_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (script_dir, out_dir) = fresh_dir("truncated-tail");
        let script = fake_scanimage(&script_dir);
        let tpl = template(&script_dir);
        set_env("FAKE_TEMPLATE", tpl.to_string_lossy().as_ref());
        set_env(
            "FAKE_COUNT",
            out_dir
                .parent()
                .unwrap()
                .join("count")
                .to_string_lossy()
                .as_ref(),
        );
        // Первая попытка: 2 полные страницы + обрезанная третья, сбой I/O.
        set_env("FAKE_TRUNCATE_ON", "1");
        set_env("FAKE_ERR_FIRST", "1");
        // После успешной докачки следующий прогон отвечает «податчик пуст».
        set_env("FAKE_EMPTY_ON", "3");

        let (result, events, invocations) =
            run_batch(&script, &out_dir, 2, "sane_read: Error during device I/O");
        let files = result.expect("докачка переписывает битую страницу и завершает пакет");
        assert_eq!(files.len(), 4, "2 страницы первой попытки + 2 докачки");
        // Событий PageDone 5, а не 4: битая страница успела эмитить PageDone
        // в первой попытке (файл уже существовал), после удаления и переписи
        // событие пришло снова. GUI дедуплицирует повторный PageDone по пути
        // страницы (см. add_scanned_page), дублей в документе нет.
        assert_eq!(events.len(), 5);
        assert_eq!(
            invocations, 3,
            "пакет + докачка + проверка податчика: {invocations}"
        );
        // Каждая страница на диске полностью читается (битой не осталось).
        for f in &files {
            let img = image::ImageReader::open(f)
                .unwrap()
                .with_guessed_format()
                .unwrap()
                .decode();
            assert!(img.is_ok(), "страница {} должна читаться целиком", f.display());
        }

        let _ = std::env::remove_var("FAKE_COUNT");
        let _ = std::env::remove_var("FAKE_TRUNCATE_ON");
        let _ = std::env::remove_var("FAKE_ERR_FIRST");
        let _ = std::env::remove_var("FAKE_EMPTY_ON");
        let _ = std::fs::remove_dir_all(out_dir.parent().unwrap());
    }

    /// Драйвер завершает пакет ошибкой «податчик пуст» после последней
    /// страницы (ненулевой код scanimage, но все страницы записаны) —
    /// пакет считается успешным.
    #[test]
    fn feeder_empty_after_pages_is_success() {
        let _g = SCAN_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (script_dir, out_dir) = fresh_dir("no-docs");
        let script = fake_scanimage(&script_dir);
        let tpl = template(&script_dir);
        set_env("FAKE_TEMPLATE", tpl.to_string_lossy().as_ref());
        // Второй прогон (проверка податчика) — «податчик пуст» без страниц.
        set_env("FAKE_EMPTY_ON", "2");

        let (result, events, _) = run_batch(
            &script,
            &out_dir,
            4,
            "sane_start: Document feeder out of documents",
        );
        let files = result.expect("пакет с ошибкой NO_DOCS в конце — успешный");
        assert_eq!(files.len(), 4);
        assert_eq!(events.len(), 4);
        let _ = std::env::remove_var("FAKE_EMPTY_ON");
        let _ = std::fs::remove_dir_all(out_dir.parent().unwrap());
    }

    /// ГЛАВНЫЙ РЕГРЕССИОННЫЙ ТЕСТ «ПОКАЗЫВАЕТ ТОЛЬКО ПЕРВУЮ СТРАНИЦУ»:
    /// устройство (Pantum/Ricoh через sane-airscan) за один запуск scanimage
    /// отдаёт ровно одну страницу и выходит с кодом 0 — податчик при этом
    /// НЕ опустел. Прежде задание завершалось с одной страницей; теперь
    /// чистый прогон с новыми страницами продолжается прогонами
    /// (--batch-start продолжает нумерацию) до «податчик пуст».
    #[test]
    fn one_page_per_run_collects_whole_stack() {
        let _g = SCAN_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (script_dir, out_dir) = fresh_dir("per-run");
        let script = fake_scanimage(&script_dir);
        let tpl = template(&script_dir);
        set_env("FAKE_TEMPLATE", tpl.to_string_lossy().as_ref());
        set_env("SCANIMAGE_BIN", script.to_string_lossy().as_ref());
        set_env("FAKE_PAGES", "1");
        // Прогоны 1-4 отдают по странице, прогон 5 — «податчик пуст».
        set_env("FAKE_EMPTY_ON", "5");
        let count = out_dir.parent().unwrap().join("fake-count.txt");
        let _ = std::fs::remove_file(&count);
        set_env("FAKE_COUNT", count.to_string_lossy().as_ref());
        let log = out_dir.parent().unwrap().join("invocations.log");
        let _ = std::fs::remove_file(&log);
        set_env("FAKE_LOG", log.to_string_lossy().as_ref());

        let pages = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = pages.clone();
        let backend = ScanimageBackend::new();
        let opts = crate::options::ScanOptions {
            resolution: 300,
            mode: crate::options::ScanMode::Color,
            source: crate::options::ScanSource::Adf,
            format: crate::options::PageFormat::A4,
        };
        let result = backend.scan("test-device", &opts, &out_dir, &move |p| {
            if let ScanProgress::PageDone(n, path) = p {
                sink.lock().unwrap().push((n, path.display().to_string()));
            }
        });

        let files = result.expect("стек из четырёх страниц собирается по одной за прогон");
        assert_eq!(files.len(), 4, "по странице за прогон — весь стек собран");
        assert_eq!(pages.lock().unwrap().len(), 4, "PageDone на каждую страницу");
        let nums: Vec<u32> = pages.lock().unwrap().iter().map(|(n, _)| *n).collect();
        assert_eq!(nums, vec![1, 2, 3, 4], "номера страниц сквозные, без дублей");
        let invocations = std::fs::read_to_string(
            out_dir.parent().unwrap().join("invocations.log"),
        )
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.contains("--help"))
        .count();
        assert_eq!(invocations, 5, "4 прогона по странице + проверка податчика");
        let _ = std::env::remove_var("FAKE_PAGES");
        let _ = std::env::remove_var("FAKE_EMPTY_ON");
        let _ = std::env::remove_var("FAKE_COUNT");
        let _ = std::fs::remove_dir_all(out_dir.parent().unwrap());
    }

    /// Драйвер не поддерживает --batch-start («unrecognized option» при
    /// продолжении): страницы первого прогона не теряются, задание
    /// завершается успехом без ложной ошибки.
    #[test]
    fn batch_start_unsupported_returns_first_run_pages() {
        let _g = SCAN_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (script_dir, out_dir) = fresh_dir("no-batch-start");
        let script = fake_scanimage(&script_dir);
        let tpl = template(&script_dir);
        set_env("FAKE_TEMPLATE", tpl.to_string_lossy().as_ref());
        set_env("SCANIMAGE_BIN", script.to_string_lossy().as_ref());
        set_env("FAKE_PAGES", "2");
        set_env("FAKE_NO_BATCH_START", "1");
        let count = out_dir.parent().unwrap().join("fake-count.txt");
        let _ = std::fs::remove_file(&count);
        set_env("FAKE_COUNT", count.to_string_lossy().as_ref());
        let log = out_dir.parent().unwrap().join("invocations.log");
        let _ = std::fs::remove_file(&log);
        set_env("FAKE_LOG", log.to_string_lossy().as_ref());

        let backend = ScanimageBackend::new();
        let opts = crate::options::ScanOptions {
            resolution: 300,
            mode: crate::options::ScanMode::Color,
            source: crate::options::ScanSource::Adf,
            format: crate::options::PageFormat::A4,
        };
        let result = backend.scan("test-device", &opts, &out_dir, &|_| {});

        let files = result
            .expect("страницы первого прогона не должны теряться из-за --batch-start");
        assert_eq!(files.len(), 2);
        let invocations = std::fs::read_to_string(
            out_dir.parent().unwrap().join("invocations.log"),
        )
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.contains("--help"))
        .count();
        assert_eq!(invocations, 2, "первый прогон + неудачная попытка продолжения");
        let _ = std::env::remove_var("FAKE_PAGES");
        let _ = std::env::remove_var("FAKE_NO_BATCH_START");
        let _ = std::env::remove_var("FAKE_COUNT");
        let _ = std::fs::remove_dir_all(out_dir.parent().unwrap());
    }

    /// Настоящий отказ опций (до первого кадра, страниц нет) — повтор без
    /// геометрии выполняется, как и раньше.
    #[test]
    fn option_rejection_still_retries() {
        let _g = SCAN_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (script_dir, out_dir) = fresh_dir("unrecognized");
        let script = fake_scanimage(&script_dir);
        let tpl = template(&script_dir);
        set_env("FAKE_TEMPLATE", tpl.to_string_lossy().as_ref());

        let (result, events, invocations) =
            run_batch(&script, &out_dir, 0, "unrecognized option --y");
        assert!(result.is_err());
        assert_eq!(events.len(), 0);
        assert_eq!(invocations, 2, "повтор без геометрии выполнен");
        let _ = std::fs::remove_dir_all(out_dir.parent().unwrap());
    }

    /// ГЛАВНЫЙ РЕГРЕССИОННЫЙ ТЕСТ IP-СКАНЕРА: устройство добавлено по IP,
    /// TCP-проверку прошло (порт отвечает), но eSCL по этому URI не работает
    /// (у МФУ Ricoh/Pantum сканирование на другом порту или только в WSD).
    /// Раньше один синтезированный URI падал с «Invalid argument» и скан
    /// не выполнялся вовсе. Теперь перебираем варианты URI, пока какой-нибудь
    /// не откроется: fейковый scanimage читает airscan.conf и падает на escl,
    /// работает на wsd.
    #[test]
    fn manual_device_falls_back_to_next_uri() {
        let _g = SCAN_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("scan-manual-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let script_dir = base.join("bin");
        let out_dir = base.join("job");
        std::fs::create_dir_all(&script_dir).unwrap();
        std::fs::create_dir_all(&out_dir).unwrap();

        let script = script_dir.join("scanimage");
        std::fs::write(
            &script,
            r#"#!/bin/sh
echo "$@" >> "$FAKE_LOG"
case "$*" in
  *--help*) exit 0 ;;
esac
uri=$(grep -o 'uri = "[^"]*"' "$SANE_CONFIG_DIR/airscan.conf" 2>/dev/null | head -1)
case "$uri" in
  *escl:*)
    echo "scanimage: open of device airscan:Office failed: Invalid argument" >&2
    exit 1
    ;;
esac
# WSD-кандидат: первый прогон пишет страницы, последующие отвечают
# «податчик пуст» (проверка податчика после чистого прогона).
wsdrun=$(cat "$FAKE_WSD_STATE" 2>/dev/null || echo 0)
wsdrun=$((wsdrun+1))
echo "$wsdrun" > "$FAKE_WSD_STATE"
if [ "$wsdrun" -ge 2 ]; then
  echo "scanimage: Document feeder out of documents" >&2
  exit 1
fi
start=1
for a in "$@"; do
  case "$a" in
    --batch-start=*) start="${a#--batch-start=}" ;;
  esac
done
i=$start
end=$((start + FAKE_PAGES - 1))
while [ "$i" -le "$end" ]; do
  cp "$FAKE_TEMPLATE" "$(printf 'page-%04d.tiff' "$i")"
  i=$((i+1))
done
exit 0
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let tpl = template(&script_dir);
        set_env("SCANIMAGE_BIN", script.to_string_lossy().as_ref());
        set_env("FAKE_TEMPLATE", tpl.to_string_lossy().as_ref());
        set_env("FAKE_PAGES", "2");
        let log = base.join("invocations.log");
        let _ = std::fs::remove_file(&log);
        set_env("FAKE_LOG", log.to_string_lossy().as_ref());
        let wsds = base.join("fake-wsd-state.txt");
        let _ = std::fs::remove_file(&wsds);
        set_env("FAKE_WSD_STATE", wsds.to_string_lossy().as_ref());

        // resolve_manual_endpoint требует живой TCP-порт: слушаем ephemeral.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        // Порт в URI «пользователя» и в синтезе совпадает — кандидат один escl.
        let device = format!("manual|escl|127.0.0.1|{port}|Office|escl:http://127.0.0.1:{port}/eSCL");

        let backend = ScanimageBackend::new();
        let opts = crate::options::ScanOptions {
            resolution: 300,
            mode: crate::options::ScanMode::Color,
            source: crate::options::ScanSource::Adf,
            format: crate::options::PageFormat::A4,
        };
        let result = backend.scan(&device, &opts, &out_dir, &|_| {});

        let files = result.expect("WSD-фолбэк должен вернуть страницы");
        assert_eq!(files.len(), 2, "все страницы со второго варианта URI");
        let invocations = std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.contains("--help"))
            .count();
        // Геометрия-ретрай срабатывает на каждом escl-кандидате (ошибка
        // «Invalid argument» неоднозначна: то ли URI, то ли -l/-t/-x/-y), поэтому
        // 2 escl-кандидата × 2 попытки + 2 wsd (пакет + проверка податчика).
        assert_eq!(invocations, 6, "escl не открылся (2 кандидата × 2), wsd открылся (2)");
        let _ = std::fs::remove_dir_all(base);
        drop(listener);
    }
}
