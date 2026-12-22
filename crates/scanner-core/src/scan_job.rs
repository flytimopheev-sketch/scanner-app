//! События задания и протокол worker <-> GUI (JSON lines через stdin/stdout).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::errors::ScannerError;

/// События, приходящие от воркера во время сканирования.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ScanEvent {
    Started,
    PageStarted { page: u32 },
    PageProgress { page: u32, percent: f32 },
    PageDone { page: u32, path: String },
    Finished { pages: u32, files: Vec<String> },
    /// Сбой задания. `files` — страницы, успевшие записаться до ошибки
    /// (сбой мог оборвать передачу PageDone): GUI добавит их в документ.
    /// `default` — совместимость протокола со старыми воркерами.
    Failed {
        code: String,
        error: String,
        #[serde(default)]
        files: Vec<String>,
    },
    Cancelled,
}

/// Запросы к воркеру.
/// Clone нужен GUI-клиенту: при смерти воркера запрос повторяется
/// после ленивого перезапуска процесса.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Ping,
    ListDevices,
    Capabilities { device: String },
    Scan { device: String, options: crate::options::ScanOptions, out_dir: String },
    Cancel,
    TestIp { address: String, protocol: Option<String> },
    /// Предпросмотр планшета в низком разрешении (страница НЕ попадает в документ).
    Preview { device: String, dpi: u32, out_dir: String },
    Shutdown,
}

/// Запрос к воркеру с идентификатором для сопоставления ответов.
#[derive(Debug, Serialize, Deserialize)]
pub struct WorkerRequest {
    pub id: u64,
    #[serde(flatten)]
    pub request: Request,
}

/// Ответы и события воркера.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Response {
    /// Ответ на запрос с совпадающим id.
    Ok { id: u64, result: serde_json::Value },
    Err { id: u64, code: String, message: String },
    /// Незапрашиваемое событие прогресса.
    Event { event: ScanEvent },
}

/// Результаты операций (сериализуются в `Response::Ok.result`).
#[derive(Debug, Serialize, Deserialize)]
pub struct DeviceListResult {
    pub devices: Vec<crate::device::ScannerDevice>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CapabilitiesResult {
    pub capabilities: crate::backend::DeviceCapabilities,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ScanResult {
    pub pages: u32,
    pub files: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TestIpResult {
    pub test: crate::backend::TestResult,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PreviewResult {
    pub path: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PingResult {
    pub version: String,
}

/// Запуск задания в отдельном потоке с отправкой событий в канал.
pub fn run_scan_job(
    backend: std::sync::Arc<dyn crate::backend::ScannerBackend>,
    device: String,
    options: crate::options::ScanOptions,
    out_dir: PathBuf,
    tx: std::sync::mpsc::Sender<ScanEvent>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let _ = tx.send(ScanEvent::Started);
        let progress = |p: crate::backend::ScanProgress| {
            let ev = match p {
                crate::backend::ScanProgress::PageStarted(n) => ScanEvent::PageStarted { page: n },
                crate::backend::ScanProgress::PageProgress(n, pct) => {
                    ScanEvent::PageProgress { page: n, percent: pct }
                }
                crate::backend::ScanProgress::PageDone(n, path) => ScanEvent::PageDone {
                    page: n,
                    path: path.to_string_lossy().into_owned(),
                },
            };
            let _ = tx.send(ev);
        };

        match backend.scan(&device, &options, &out_dir, &progress) {
            Ok(files) => {
                // Сердцебиение перед пост-обработкой: обрезка страниц до
                // формата на больших кадрах (A3/600 DPI) занимает десятки
                // секунд — GUI не должен счесть задание зависшим.
                let _ = tx.send(ScanEvent::PageProgress { page: 0, percent: -1.0 });
                // Пост-обработка: если сканер вернул область больше выбранного
                // формата (драйвер проигнорировал геометрию кадра), обрезаем
                // страницу до формата. Гарантирует «выбрал A4 — получил A4».
                let files = crop_pages_to_format(&files, &options);
                // Обрезка декодировала полноразмерные кадры — возвращаем
                // память ОС, иначе воркер «в простое» держит пик RSS задания.
                crate::mem::trim_process_memory();
                let n = files.len() as u32;
                let paths = files
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                let _ = tx.send(ScanEvent::Finished { pages: n, files: paths });
            }
            Err(ScannerError::Cancelled) => {
                let _ = tx.send(ScanEvent::Cancelled);
            }
            Err(e) => {
                // Страницы, успевшие записаться до сбоя: GUI добавит их в
                // документ (PageDone по ним мог не дойти — сбой оборвал
                // передачу событий или случился между опросами).
                let files: Vec<String> = crate::scanimage::collect_batch_files(&out_dir)
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                let _ = tx.send(ScanEvent::Failed {
                    code: e.code().to_string(),
                    error: e.to_string(),
                    files,
                });
            }
        }
    })
}

/// Допуск к размеру: драйверы часто возвращают кадр на 1-2% больше/меньше
/// заявленного формата (например, Letter-вместо-A4-миллиметров) — такой кадр
/// пользовательским не считается «лишним» и не режется.
const FORMAT_CROP_TOLERANCE: f32 = 1.04;

/// Обрезка страниц до выбранного формата по фактическому DPI.
///
/// Якорь: планшет — левый верхний угол (документ кладут к метке стекла),
/// податчик — центр окна (лист идёт по центру тракта).
/// Страницы меньше формата (устройство не умеет больше) не увеличиваются.
fn crop_pages_to_format(
    files: &[std::path::PathBuf],
    options: &crate::options::ScanOptions,
) -> Vec<std::path::PathBuf> {
    use crate::imageproc;
    use crate::options::{PageFormat, ScanSource};

    if options.format == PageFormat::Max || files.is_empty() {
        return files.to_vec();
    }
    let dpi = options.resolution.max(1) as f32;
    let (w_mm, h_mm) = options.format.size_mm();
    let exp_w = (w_mm / 25.4 * dpi).round() as u32;
    let exp_h = (h_mm / 25.4 * dpi).round() as u32;
    if exp_w == 0 || exp_h == 0 {
        return files.to_vec();
    }
    let anchor_top_left = options.source == ScanSource::Flatbed;

    let mut out = Vec::with_capacity(files.len());
    let mut cropped_any = false;
    for path in files {
        // Размер читаем из заголовка файла (дёшево): полный decode нужен
        // только страницам, которые действительно придётся обрезать.
        let dims = image::ImageReader::open(path)
            .ok()
            .and_then(|r| r.with_guessed_format().ok())
            .and_then(|r| r.into_dimensions().ok());
        let (w, h) = match dims {
            Some(d) => d,
            None => {
                out.push(path.clone());
                continue;
            }
        };
        let oversized_w = w as f32 > exp_w as f32 * FORMAT_CROP_TOLERANCE;
        let oversized_h = h as f32 > exp_h as f32 * FORMAT_CROP_TOLERANCE;
        if !oversized_w && !oversized_h {
            out.push(path.clone());
            continue;
        }
        let Ok(img) = imageproc::load(path) else {
            out.push(path.clone());
            continue;
        };
        let cropped = imageproc::crop_to_px(img, exp_w, exp_h, anchor_top_left);
        match imageproc::save(&cropped, path, 95) {
            Ok(()) => {
                cropped_any = true;
                log::info!(
                    "страница {}: {}x{} -> {}x{} (формат {})",
                    path.display(),
                    w,
                    h,
                    cropped.width(),
                    cropped.height(),
                    options.format.key()
                );
            }
            Err(e) => log::warn!("не удалось обрезать {}: {e}", path.display()),
        }
        out.push(path.clone());
    }
    if cropped_any {
        log::info!("выполнена подгонка страниц под формат {}", options.format.key());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Пост-обрезка: кадр «на всё стекло» ужимается до A4 при 300 DPI,
    /// кадр точного размера не трогается, «Максимальный» не обрабатывается.
    #[test]
    fn crop_pages_to_format_cuts_oversized_pages() {
        use crate::options::{PageFormat, ScanMode, ScanOptions, ScanSource};
        let dir = std::env::temp_dir().join(format!("scan-crop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let opts = ScanOptions {
            resolution: 300,
            mode: ScanMode::Color,
            source: ScanSource::Flatbed,
            format: PageFormat::A4,
        };
        let exp_w = (210.0f32 / 25.4 * 300.0).round() as u32; // 2480
        let exp_h = (297.0f32 / 25.4 * 300.0).round() as u32; // 3508

        // Кадр больше A4 (например, всё стекло).
        let big_path = dir.join("page-0001.tiff");
        crate::imageproc::save(
            &image::DynamicImage::new_rgb8(2600, 3700),
            &big_path,
            95,
        )
        .unwrap();
        // Кадр точно A4.
        let exact_path = dir.join("page-0002.tiff");
        crate::imageproc::save(
            &image::DynamicImage::new_rgb8(exp_w, exp_h),
            &exact_path,
            95,
        )
        .unwrap();

        let out = crop_pages_to_format(&[big_path.clone(), exact_path.clone()], &opts);
        assert_eq!(out.len(), 2);
        let dims = image::ImageReader::open(&out[0])
            .unwrap()
            .into_dimensions()
            .unwrap();
        assert_eq!(dims, (exp_w, exp_h), "кадр со стекла должен стать A4");
        let dims = image::ImageReader::open(&out[1])
            .unwrap()
            .into_dimensions()
            .unwrap();
        assert_eq!(dims, (exp_w, exp_h), "точный A4 не трогаем");

        // «Максимальный» формат не режется. Файл пересоздаём: предыдущая
        // проверка обрезала его на месте до A4.
        crate::imageproc::save(
            &image::DynamicImage::new_rgb8(2600, 3700),
            &big_path,
            95,
        )
        .unwrap();
        let mut max_opts = opts;
        max_opts.format = PageFormat::Max;
        let out = crop_pages_to_format(&[big_path.clone()], &max_opts);
        let dims = image::ImageReader::open(&out[0])
            .unwrap()
            .into_dimensions()
            .unwrap();
        assert_eq!(dims, (2600, 3700));

        // Кадр меньше формата (устройство не умеет больше) не увеличивается.
        let small_path = dir.join("page-0003.tiff");
        crate::imageproc::save(
            &image::DynamicImage::new_rgb8(1000, 1400),
            &small_path,
            95,
        )
        .unwrap();
        let out = crop_pages_to_format(&[small_path.clone()], &opts);
        let dims = image::ImageReader::open(&out[0])
            .unwrap()
            .into_dimensions()
            .unwrap();
        assert_eq!(dims, (1000, 1400));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
