//! Boucle de fond : capture → détection de changement → OCR → traduction → overlay.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use image::RgbaImage;
use xcap::Monitor;

use crate::capture::{self, ChangeDetector};
use crate::config::{Config, Region};
use crate::ocr::{Tesseract, TextBlock};
use crate::translate::CachedTranslator;
use crate::vision::{self, Gray, Rect};

/// Bloc traduit prêt à afficher. Coordonnées en pixels physiques, relatives à l'écran capturé.
#[derive(Debug, Clone)]
pub struct RenderBlock {
    /// Identifiant stable tant que le bloc reste à l'écran (sert aux animations).
    pub id: u64,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub line_height: f32,
    pub source: String,
    pub text: String,
    pub bg: [u8; 3],
    pub fg: [u8; 3],
}

#[derive(Debug, Clone)]
pub struct Status {
    pub text: String,
    pub error: bool,
    pub at: Instant,
}

#[derive(Default)]
pub struct OverlayState {
    pub blocks: Vec<RenderBlock>,
    pub status: Option<Status>,
}

/// État partagé entre la boucle de fond et la fenêtre.
pub struct Shared {
    pub enabled: AtomicBool,
    /// Mode `hide` : la fenêtre ne dessine rien tant que ce drapeau est levé.
    pub hidden_for_capture: AtomicBool,
    pub quit: AtomicBool,
    pub state: Mutex<OverlayState>,
    /// Zones réellement dessinées par l'overlay (pixels physiques). En mode `hide`, le
    /// mode direct les ignore pour ne pas prendre ses propres traductions pour du nouveau texte.
    pub drawn: Mutex<Vec<Rect>>,
    /// Zone traduite (mode direct), modifiable à la souris pendant l'exécution.
    pub region: Mutex<Option<Region>>,
    /// Sélection de zone en cours : l'overlay capte la souris, le moteur attend.
    pub selecting: AtomicBool,
}

impl Shared {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled: AtomicBool::new(enabled),
            hidden_for_capture: AtomicBool::new(false),
            quit: AtomicBool::new(false),
            state: Mutex::new(OverlayState::default()),
            drawn: Mutex::new(Vec::new()),
            region: Mutex::new(None),
            selecting: AtomicBool::new(false),
        }
    }

    pub fn set_status(&self, text: impl Into<String>, error: bool) {
        let mut st = self.state.lock().unwrap();
        st.status = Some(Status {
            text: text.into(),
            error,
            at: Instant::now(),
        });
    }

    pub fn clear_error(&self) {
        let mut st = self.state.lock().unwrap();
        if st.status.as_ref().is_some_and(|s| s.error) {
            st.status = None;
        }
    }
}

/// OCR + traduction d'une image. Utilisé par la boucle et par `--once` / `--image`.
pub struct Processor {
    pub ocr: Tesseract,
    pub translator: CachedTranslator,
    /// Processus Tesseract en parallèle pour `process` (voir `OcrConfig::worker_threads`).
    pub threads: usize,
}

impl Processor {
    pub fn process(&mut self, img: &RgbaImage) -> Result<Vec<RenderBlock>> {
        let (w, h) = img.dimensions();
        let full = Rect::new(0, 0, w as i32, h as i32);
        let blocks = self.recognize_regions(img, &[full], self.threads)?;
        self.translate_blocks(img, blocks)
    }

    /// OCR des seules zones `crops` (pixels de `img`), lancé en parallèle sur `threads`
    /// processus Tesseract. Coordonnées relatives à `img`.
    ///
    /// Une zone haute (l'écran entier lors d'une première passe) est découpée en bandes
    /// horizontales le long des espaces entre les lignes (`vision::split_bands`), lues en
    /// parallèle : un seul Tesseract sur 1920x1080 prend plusieurs secondes sur un portable.
    pub fn recognize_regions(
        &self,
        img: &RgbaImage,
        crops: &[Rect],
        threads: usize,
    ) -> Result<Vec<TextBlock>> {
        let threads = threads.max(1);
        let tall = |c: &Rect| c.h >= 2 * vision::MIN_BAND;
        let mut parts: Vec<Rect> = Vec::with_capacity(crops.len());
        if threads > 1 && crops.iter().any(tall) {
            let gray = Gray::from_rgba(img, vision::factor_for(img.width()));
            for c in crops {
                if tall(c) {
                    parts.extend(vision::split_bands(&gray, c, threads));
                } else {
                    parts.push(*c);
                }
            }
            if parts.len() > crops.len() {
                tracing::debug!("{} zone(s) lue(s) en {} bande(s)", crops.len(), parts.len());
            }
        } else {
            parts.extend_from_slice(crops);
        }
        let ocr = &self.ocr;
        let mut results: Vec<Result<Vec<TextBlock>>> = Vec::with_capacity(parts.len());
        for chunk in parts.chunks(threads) {
            std::thread::scope(|s| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|c| {
                        s.spawn(move || {
                            let sub = image::imageops::crop_imm(
                                img, c.x as u32, c.y as u32, c.w as u32, c.h as u32,
                            )
                            .to_image();
                            ocr.recognize(&sub).map(|blocks| {
                                blocks
                                    .into_iter()
                                    .map(|mut b| {
                                        b.x += c.x as f32;
                                        b.y += c.y as f32;
                                        b
                                    })
                                    .collect::<Vec<_>>()
                            })
                        })
                    })
                    .collect();
                for hd in handles {
                    results.push(
                        hd.join()
                            .unwrap_or_else(|_| Err(anyhow::anyhow!("thread OCR interrompu"))),
                    );
                }
            });
        }
        let mut blocks = Vec::new();
        for r in results {
            blocks.extend(r?);
        }
        Ok(blocks)
    }

    /// Sépare les blocs dont la traduction est déjà en cache (prêts à afficher, sans réseau)
    /// de ceux qu'il faut encore traduire.
    pub fn split_cached(
        &self,
        img: &RgbaImage,
        blocks: Vec<TextBlock>,
    ) -> (Vec<RenderBlock>, Vec<TextBlock>) {
        let mut ready = Vec::new();
        let mut missing = Vec::new();
        for b in blocks {
            match self.translator.cached(&b.text) {
                Some(t) => ready.push(render_block(img, &b, t.to_string(), ready.len() as u64)),
                None => missing.push(b),
            }
        }
        (ready, missing)
    }

    pub fn translate_blocks(
        &mut self,
        img: &RgbaImage,
        blocks: Vec<TextBlock>,
    ) -> Result<Vec<RenderBlock>> {
        if blocks.is_empty() {
            return Ok(Vec::new());
        }
        let texts: Vec<String> = blocks.iter().map(|b| b.text.clone()).collect();
        let translated = self.translator.translate(&texts)?;
        Ok(blocks
            .iter()
            .zip(translated)
            .enumerate()
            .map(|(i, (b, text))| render_block(img, b, text, i as u64))
            .collect())
    }
}

impl RenderBlock {
    /// Traduction identique au texte lu (déjà dans la langue cible, nom propre) :
    /// la dessiner par-dessus l'original n'apporte rien.
    pub fn is_untranslated(&self) -> bool {
        let key = |s: &str| -> String {
            s.chars()
                .filter(|c| c.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect()
        };
        key(&self.text) == key(&self.source)
    }
}

fn render_block(img: &RgbaImage, b: &TextBlock, text: String, id: u64) -> RenderBlock {
    let bg = border_color(img, b);
    RenderBlock {
        id,
        x: b.x,
        y: b.y,
        w: b.w,
        h: b.h,
        line_height: b.line_height,
        source: b.text.clone(),
        text,
        bg,
        fg: contrast(bg),
    }
}

/// Couleur moyenne autour du bloc : le fond de la traduction se fond dans l'interface.
pub fn border_color(img: &RgbaImage, b: &TextBlock) -> [u8; 3] {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return [0, 0, 0];
    }
    let pad = 3.0;
    let x0 = (b.x - pad).max(0.0) as u32;
    let y0 = (b.y - pad).max(0.0) as u32;
    let x1 = ((b.x + b.w + pad) as u32).min(w - 1);
    let y1 = ((b.y + b.h + pad) as u32).min(h - 1);
    let mut sum = [0u64; 3];
    let mut n = 0u64;
    let mut add = |x: u32, y: u32| {
        let p = img.get_pixel(x, y).0;
        sum[0] += p[0] as u64;
        sum[1] += p[1] as u64;
        sum[2] += p[2] as u64;
        n += 1;
    };
    let step = 2;
    for x in (x0..=x1).step_by(step) {
        add(x, y0);
        add(x, y1);
    }
    for y in (y0..=y1).step_by(step) {
        add(x0, y);
        add(x1, y);
    }
    if n == 0 {
        return [0, 0, 0];
    }
    [(sum[0] / n) as u8, (sum[1] / n) as u8, (sum[2] / n) as u8]
}

pub fn contrast(bg: [u8; 3]) -> [u8; 3] {
    let lum = (bg[0] as u32 * 299 + bg[1] as u32 * 587 + bg[2] as u32 * 114) / 1000;
    if lum > 140 {
        [18, 18, 18]
    } else {
        [242, 242, 242]
    }
}

pub struct Worker {
    /// Index de l'écran. Le `Monitor` est ouvert dans le thread de capture :
    /// sous Windows il contient un `HMONITOR`, qui ne peut pas changer de thread.
    pub monitor_index: usize,
    pub processor: Processor,
    pub shared: Arc<Shared>,
    pub hide_mode: bool,
    pub config: Config,
    /// Réveille la fenêtre (egui `request_repaint`).
    pub wake: Box<dyn Fn() + Send>,
}

impl Worker {
    pub fn spawn(self) -> std::thread::JoinHandle<()> {
        std::thread::Builder::new()
            .name("ostranslator-pipeline".into())
            .spawn(move || self.run())
            .expect("création du thread de capture")
    }

    fn run(mut self) {
        let interval = Duration::from_millis(self.config.capture.interval_ms.max(100));
        let hide_delay = Duration::from_millis(self.config.capture.hide_delay_ms);
        let mut detector = ChangeDetector::new(self.config.capture.change_threshold);
        let mut was_enabled = true;
        let mut monitor: Option<Monitor> = None;

        while !self.shared.quit.load(Ordering::Relaxed) {
            if !self.shared.enabled.load(Ordering::Relaxed) {
                if was_enabled {
                    self.shared.state.lock().unwrap().blocks.clear();
                    (self.wake)();
                    detector = ChangeDetector::new(self.config.capture.change_threshold);
                    was_enabled = false;
                }
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            was_enabled = true;
            let started = Instant::now();

            if monitor.is_none() {
                match capture::select_monitor(Some(self.monitor_index)) {
                    Ok((m, _)) => monitor = Some(m),
                    Err(e) => {
                        self.shared
                            .set_status(format!("Écran indisponible : {e:#}"), true);
                        (self.wake)();
                        std::thread::sleep(Duration::from_secs(2));
                        continue;
                    }
                }
            }
            let Some(mon) = monitor.as_ref() else {
                continue;
            };

            // Mode hide : on efface l'overlay le temps de la capture (inutile s'il est vide).
            let must_hide = self.hide_mode && !self.shared.state.lock().unwrap().blocks.is_empty();
            if must_hide {
                self.shared
                    .hidden_for_capture
                    .store(true, Ordering::Release);
                (self.wake)();
                std::thread::sleep(hide_delay);
            }
            let captured = mon.capture_image();
            if must_hide {
                self.shared
                    .hidden_for_capture
                    .store(false, Ordering::Release);
                (self.wake)();
            }

            match captured {
                Err(e) => {
                    self.shared
                        .set_status(format!("Capture impossible : {e}"), true);
                    (self.wake)();
                }
                Ok(img) => {
                    if detector.changed(&img) && self.shared.enabled.load(Ordering::Relaxed) {
                        match self.processor.process(&img) {
                            Ok(blocks) => {
                                tracing::debug!(
                                    "{} bloc(s) traduit(s) en {:?}",
                                    blocks.len(),
                                    started.elapsed()
                                );
                                self.shared.state.lock().unwrap().blocks = blocks;
                                self.shared.clear_error();
                            }
                            Err(e) => {
                                tracing::warn!("{e:#}");
                                self.shared.set_status(format!("{e:#}"), true);
                            }
                        }
                        (self.wake)();
                    }
                }
            }

            if let Some(rest) = interval.checked_sub(started.elapsed()) {
                std::thread::sleep(rest);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn untranslated_block_is_detected() {
        let block = |source: &str, text: &str| RenderBlock {
            id: 0,
            x: 0.0,
            y: 0.0,
            w: 10.0,
            h: 10.0,
            line_height: 10.0,
            source: source.into(),
            text: text.into(),
            bg: [0; 3],
            fg: [255; 3],
        };
        assert!(block("Voulez-vous quitter ?", "Voulez-vous quitter?").is_untranslated());
        assert!(block("Netflix", "netflix").is_untranslated());
        assert!(!block("Press any key", "Appuyez sur une touche").is_untranslated());
    }

    #[test]
    fn border_color_samples_surroundings() {
        let mut img = RgbaImage::from_pixel(200, 100, Rgba([250, 250, 250, 255]));
        for y in 40..60 {
            for x in 50..150 {
                img.put_pixel(x, y, Rgba([0, 0, 0, 255]));
            }
        }
        let b = TextBlock {
            text: "x".into(),
            x: 50.0,
            y: 40.0,
            w: 100.0,
            h: 20.0,
            lines: 1,
            line_height: 20.0,
        };
        let c = border_color(&img, &b);
        assert!(
            c.iter().all(|v| *v > 240),
            "fond attendu clair, obtenu {c:?}"
        );
        assert_eq!(contrast(c), [18, 18, 18]);
    }

    #[test]
    fn border_color_clamps_at_image_edges() {
        let img = RgbaImage::from_pixel(10, 10, Rgba([10, 20, 30, 255]));
        let b = TextBlock {
            text: "x".into(),
            x: 0.0,
            y: 0.0,
            w: 50.0,
            h: 50.0,
            lines: 1,
            line_height: 10.0,
        };
        assert_eq!(border_color(&img, &b), [10, 20, 30]);
        assert_eq!(contrast([10, 20, 30]), [242, 242, 242]);
    }
}
