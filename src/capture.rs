use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use image::RgbaImage;
use xcap::Monitor;

#[derive(Debug, Clone)]
pub struct MonitorInfo {
    pub index: usize,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f32,
    pub primary: bool,
}

fn describe(index: usize, m: &Monitor) -> Result<MonitorInfo> {
    Ok(MonitorInfo {
        index,
        name: m.name().unwrap_or_default(),
        x: m.x()?,
        y: m.y()?,
        width: m.width()?,
        height: m.height()?,
        scale_factor: m.scale_factor().unwrap_or(1.0),
        primary: m.is_primary().unwrap_or(false),
    })
}

pub fn list_monitors() -> Result<Vec<MonitorInfo>> {
    let monitors = Monitor::all().context("énumération des écrans impossible")?;
    monitors
        .iter()
        .enumerate()
        .map(|(i, m)| describe(i, m))
        .collect()
}

/// Écran à capturer : l'index demandé, sinon l'écran principal, sinon le premier.
pub fn select_monitor(index: Option<usize>) -> Result<(Monitor, MonitorInfo)> {
    let mut monitors = Monitor::all().context("énumération des écrans impossible")?;
    if monitors.is_empty() {
        return Err(anyhow!("aucun écran détecté"));
    }
    let idx = match index {
        Some(i) if i < monitors.len() => i,
        Some(i) => {
            return Err(anyhow!(
                "écran {i} introuvable ({} détecté(s))",
                monitors.len()
            ));
        }
        None => monitors
            .iter()
            .position(|m| m.is_primary().unwrap_or(false))
            .unwrap_or(0),
    };
    let monitor = monitors.swap_remove(idx);
    let info = describe(idx, &monitor)?;
    Ok((monitor, info))
}

/// Session Wayland (la capture directe y est souvent refusée, sous GNOME notamment).
pub fn is_wayland() -> bool {
    cfg!(target_os = "linux")
        && (std::env::var_os("WAYLAND_DISPLAY").is_some()
            || std::env::var("XDG_SESSION_TYPE").is_ok_and(|t| t == "wayland"))
}

/// Flux d'images continu, quand il vaut mieux que des captures successives :
/// Windows (DXGI, rapide), ou Wayland quand la capture directe est refusée (portail
/// ScreenCast : le système demande quel écran partager). `None` : captures successives.
pub fn open_stream(monitor: &Monitor, fps: u32) -> Result<Option<FrameStream>> {
    #[cfg(windows)]
    {
        let opts = xcap::VideoRecorderOptions::default().fps(fps.clamp(1, 60));
        match monitor
            .video_recorder_with_options(opts)
            .and_then(|(rec, rx)| rec.start().map(|()| FrameStream::from_recorder(rec, rx)))
        {
            Ok(r) => Ok(Some(r)),
            Err(e) => {
                tracing::warn!("enregistreur vidéo indisponible ({e}), captures successives");
                Ok(None)
            }
        }
    }
    #[cfg(not(windows))]
    {
        #[cfg(not(target_os = "linux"))]
        let _ = fps;
        if !is_wayland() {
            return Ok(None);
        }
        let direct = monitor.capture_image();
        if direct.is_ok() {
            return Ok(None);
        }
        tracing::info!(
            "capture directe refusée par Wayland ({}), passage par le portail de partage d'écran",
            direct.err().map(|e| e.to_string()).unwrap_or_default()
        );
        // Notre session mémorise l'autorisation (plus de question à chaque lancement) ;
        // l'enregistreur de xcap reste le repli.
        #[cfg(target_os = "linux")]
        match crate::wayland_stream::open(fps) {
            Ok(s) => return Ok(Some(FrameStream::new(s.frames, s.stop))),
            Err(e) => {
                tracing::warn!("partage d'écran mémorisé indisponible ({e:#}), repli sur xcap")
            }
        }
        let (rec, rx) = monitor.video_recorder().map_err(|e| {
            anyhow!(
                "partage d'écran refusé ou indisponible ({e}). Sous Wayland, accepte la \
                 demande de partage et choisis l'écran entier, ou ouvre une session X11."
            )
        })?;
        rec.start().context("démarrage du flux de capture")?;
        Ok(Some(FrameStream::from_recorder(rec, rx)))
    }
}

/// Flux d'images relevé en continu par un thread : chaque image est datée à son
/// arrivée, ce qui permet d'attendre une image postérieure à un instant donné (mode hide :
/// une image prise après l'effacement de l'overlay, pas une image encore en file).
pub struct FrameStream {
    stop: Option<Box<dyn FnOnce() + Send>>,
    slot: Arc<(Mutex<Slot>, Condvar)>,
    alive: Arc<AtomicBool>,
}

#[derive(Default)]
struct Slot {
    frame: Option<(Instant, xcap::Frame)>,
    closed: bool,
}

impl FrameStream {
    /// Flux de l'enregistreur vidéo de xcap.
    pub fn from_recorder(recorder: xcap::VideoRecorder, rx: xcap::FrameReceiver) -> FrameStream {
        FrameStream::with_source(
            move |wait| rx.recv_timeout(wait),
            move || {
                let _ = recorder.stop();
            },
        )
    }

    /// Flux générique : images reçues sur `rx`, `stop` appelé à la fermeture.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn new(
        rx: std::sync::mpsc::Receiver<xcap::Frame>,
        stop: impl FnOnce() + Send + 'static,
    ) -> FrameStream {
        FrameStream::with_source(move |wait| rx.recv_timeout(wait), stop)
    }

    fn with_source(
        mut recv: impl FnMut(Duration) -> std::result::Result<xcap::Frame, RecvTimeoutError>
        + Send
        + 'static,
        stop: impl FnOnce() + Send + 'static,
    ) -> FrameStream {
        let slot: Arc<(Mutex<Slot>, Condvar)> = Arc::default();
        let alive = Arc::new(AtomicBool::new(true));
        let (slot2, alive2) = (slot.clone(), alive.clone());
        std::thread::Builder::new()
            .name("ostranslator-stream".into())
            .spawn(move || {
                while alive2.load(Ordering::Relaxed) {
                    match recv(Duration::from_millis(200)) {
                        Ok(frame) => {
                            let (lock, cv) = &*slot2;
                            lock.lock().unwrap().frame = Some((Instant::now(), frame));
                            cv.notify_all();
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
                let (lock, cv) = &*slot2;
                lock.lock().unwrap().closed = true;
                cv.notify_all();
            })
            .expect("thread du flux de capture");
        FrameStream {
            stop: Some(Box::new(stop)),
            slot,
            alive,
        }
    }

    /// Image la plus récente arrivée après `after` (n'importe laquelle si `None`), en
    /// attendant au plus `wait`. `Err(())` : flux arrêté.
    pub fn take(
        &self,
        after: Option<Instant>,
        wait: Duration,
    ) -> std::result::Result<Option<xcap::Frame>, ()> {
        let deadline = Instant::now() + wait;
        let (lock, cv) = &*self.slot;
        let mut slot = lock.lock().unwrap();
        loop {
            if slot.closed {
                return Err(());
            }
            let fresh = slot
                .frame
                .as_ref()
                .is_some_and(|(at, _)| after.is_none_or(|a| *at >= a));
            if fresh {
                return Ok(slot.frame.take().map(|(_, f)| f));
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            slot = cv.wait_timeout(slot, deadline - now).unwrap().0;
        }
    }
}

impl Drop for FrameStream {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Relaxed);
        if let Some(stop) = self.stop.take() {
            stop();
        }
    }
}

/// Image du flux → image RGBA à la taille physique de l'écran.
pub fn frame_to_image(
    frame: xcap::Frame,
    monitor: &Monitor,
    size: (u32, u32),
) -> Result<RgbaImage> {
    let (w, h) = (frame.width, frame.height);
    let Some(img) = RgbaImage::from_raw(w, h, frame.raw) else {
        // Image HDR (pas de RGBA 8 bits) : capture classique.
        return monitor.capture_image().context("capture impossible");
    };
    if (w, h) == size || size.0 == 0 || size.1 == 0 {
        return Ok(img);
    }
    // Flux à une autre échelle (écran à mise à l'échelle) : on le ramène à la taille de
    // l'écran pour que les traductions tombent au bon endroit. Proportions différentes :
    // c'est une fenêtre qui a été partagée, pas l'écran.
    let ratio = |a: u32, b: u32| a as f64 / b as f64;
    if (ratio(w, h) - ratio(size.0, size.1)).abs() > 0.02 {
        bail!(
            "la zone partagée ({w}x{h}) n'est pas l'écran ({}x{}) : relance et choisis l'écran entier",
            size.0,
            size.1
        );
    }
    Ok(image::imageops::resize(
        &img,
        size.0,
        size.1,
        image::imageops::FilterType::Triangle,
    ))
}

/// Une seule capture (`--once`), par le portail si la capture directe est refusée.
pub fn grab(monitor: &Monitor) -> Result<RgbaImage> {
    let direct = monitor.capture_image();
    if let Ok(img) = direct {
        return Ok(img);
    }
    let size = (monitor.width()?, monitor.height()?);
    match open_stream(monitor, 5)? {
        Some(stream) => {
            let frame = stream.take(None, Duration::from_secs(10)).ok().flatten();
            frame_to_image(
                frame.context("aucune image reçue du partage d'écran")?,
                monitor,
                size,
            )
        }
        None => direct.context("capture de l'écran"),
    }
}

/// Détecte un changement significatif entre deux captures successives.
///
/// Compare une grille d'échantillons de luminance : le bruit de compression ou les
/// animations légères ne relancent pas l'OCR, un changement de texte oui.
pub struct ChangeDetector {
    threshold: f32,
    prev: Option<(u32, u32, Vec<u8>)>,
}

const GRID_W: u32 = 192;
const GRID_H: u32 = 108;
/// Écart de luminance (sur 255) à partir duquel un échantillon est considéré changé.
const SAMPLE_DELTA: i16 = 24;

impl ChangeDetector {
    pub fn new(threshold: f32) -> Self {
        Self {
            threshold,
            prev: None,
        }
    }

    fn sample(img: &RgbaImage) -> Vec<u8> {
        let (w, h) = img.dimensions();
        let mut out = Vec::with_capacity((GRID_W * GRID_H) as usize);
        for gy in 0..GRID_H {
            let y = ((gy as u64 * h as u64) / GRID_H as u64) as u32;
            for gx in 0..GRID_W {
                let x = ((gx as u64 * w as u64) / GRID_W as u64) as u32;
                let p = img.get_pixel(x.min(w - 1), y.min(h - 1)).0;
                let lum = (p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114) / 1000;
                out.push(lum as u8);
            }
        }
        out
    }

    /// `true` si l'image diffère assez de la précédente (ou s'il n'y en a pas encore).
    pub fn changed(&mut self, img: &RgbaImage) -> bool {
        let (w, h) = img.dimensions();
        if w == 0 || h == 0 {
            return false;
        }
        let cur = Self::sample(img);
        let changed = match &self.prev {
            Some((pw, ph, prev)) if *pw == w && *ph == h => {
                let diff = prev
                    .iter()
                    .zip(&cur)
                    .filter(|(a, b)| (**a as i16 - **b as i16).abs() > SAMPLE_DELTA)
                    .count();
                diff as f32 / cur.len() as f32 > self.threshold
            }
            _ => true,
        };
        if changed {
            self.prev = Some((w, h, cur));
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    fn solid(w: u32, h: u32, v: u8) -> RgbaImage {
        RgbaImage::from_pixel(w, h, Rgba([v, v, v, 255]))
    }

    #[test]
    fn first_frame_is_a_change() {
        let mut d = ChangeDetector::new(0.003);
        assert!(d.changed(&solid(640, 360, 10)));
    }

    #[test]
    fn identical_frames_do_not_change() {
        let mut d = ChangeDetector::new(0.003);
        let img = solid(640, 360, 10);
        assert!(d.changed(&img));
        assert!(!d.changed(&img));
    }

    #[test]
    fn small_noise_is_ignored_but_text_like_change_is_not() {
        let mut d = ChangeDetector::new(0.003);
        let base = solid(1920, 1080, 20);
        assert!(d.changed(&base));

        let mut noisy = base.clone();
        for p in noisy.pixels_mut().step_by(7) {
            p.0[0] = 24;
        }
        assert!(
            !d.changed(&noisy),
            "un bruit faible ne doit pas relancer l'OCR"
        );

        let mut edited = base.clone();
        for y in 100..160 {
            for x in 200..900 {
                edited.put_pixel(x, y, Rgba([240, 240, 240, 255]));
            }
        }
        assert!(
            d.changed(&edited),
            "un bloc de texte nouveau doit être détecté"
        );
    }

    #[test]
    fn resolution_change_is_a_change() {
        let mut d = ChangeDetector::new(0.003);
        assert!(d.changed(&solid(640, 360, 10)));
        assert!(d.changed(&solid(800, 600, 10)));
    }
}
