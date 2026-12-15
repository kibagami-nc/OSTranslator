use anyhow::{Context, Result, anyhow};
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
