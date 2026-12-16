//! Préparation des images avant l'OCR : agrandissement, marge, isolement du texte clair.

use image::{GrayImage, Luma, imageops};

/// Hauteur de ligne (pixels envoyés à Tesseract) où sa reconnaissance est la meilleure.
const TARGET_LINE_HEIGHT: f32 = 30.0;
/// Au-delà, l'agrandissement automatique est réduit pour borner le temps CPU.
const MAX_SCALED_PIXELS: f32 = 4_500_000.0;
/// Marge ajoutée autour de l'image : Tesseract lit mal le texte collé au bord.
pub const PAD: u32 = 10;

/// Agrandissement qui amène des lignes de `line_height` pixels vers la taille idéale
/// pour Tesseract, sans dépasser [`MAX_SCALED_PIXELS`].
pub fn auto_scale(line_height: f32, w: u32, h: u32) -> f32 {
    let wanted = (TARGET_LINE_HEIGHT / line_height.max(1.0)).clamp(1.0, 3.0);
    let area = (w as f32 + 2.0 * PAD as f32) * (h as f32 + 2.0 * PAD as f32);
    let budget = (MAX_SCALED_PIXELS / area.max(1.0)).sqrt().max(1.0);
    let s = wanted.min(budget);
    // Pas de rééchantillonnage pour un gain négligeable.
    if s < 1.15 { 1.0 } else { s }
}

/// Image envoyée à Tesseract : niveaux de gris, agrandie de `scale` puis entourée
/// d'une marge de la couleur du fond. Les coordonnées lues sont en pixels
/// agrandis, décalés de `PAD`.
pub fn prepare(gray: &GrayImage, scale: f32) -> GrayImage {
    let gray = scaled(gray, scale);
    let bg = border_background(&gray);
    pad(&gray, bg, pad_for(scale))
}

/// Niveau de gris le plus fréquent sur le bord de l'image (le fond, en général).
pub fn border_background(img: &GrayImage) -> u8 {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return 255;
    }
    let mut hist = [0u32; 32];
    let mut add = |x: u32, y: u32| hist[(img.get_pixel(x, y).0[0] >> 3) as usize] += 1;
    for x in 0..w {
        add(x, 0);
        add(x, h - 1);
    }
    for y in 0..h {
        add(0, y);
        add(w - 1, y);
    }
    let bin = (0..32).max_by_key(|&i| hist[i]).unwrap_or(31);
    // Moyenne réelle des pixels du bord tombés dans la classe dominante.
    let (mut sum, mut n) = (0u32, 0u32);
    let mut acc = |x: u32, y: u32| {
        let v = img.get_pixel(x, y).0[0];
        if (v >> 3) as usize == bin {
            sum += v as u32;
            n += 1;
        }
    };
    for x in 0..w {
        acc(x, 0);
        acc(x, h - 1);
    }
    for y in 0..h {
        acc(0, y);
        acc(w - 1, y);
    }
    (sum / n.max(1)) as u8
}

/// Texte clair difficile à lire tel quel : cerclé de sombre (sous-titres, textes de
/// jeu) ou posé sur un décor chargé.
pub fn bright_text_likely(img: &GrayImage) -> bool {
    let (w, h) = img.dimensions();
    // Sur fond sombre, le texte clair se lit déjà bien : contour ou pas, inutile de relire.
    if w < 8 || h < 8 || border_background(img) < 60 {
        return false;
    }
    let px = |x: u32, y: u32| img.get_pixel(x, y).0[0];
    let (mut bright, mut edged) = (0u32, 0u32);
    for y in 2..h - 2 {
        for x in 2..w - 2 {
            if px(x, y) < 190 {
                continue;
            }
            bright += 1;
            let dark = [(2i32, 0i32), (-2, 0), (0, 2), (0, -2)]
                .iter()
                .any(|&(dx, dy)| px((x as i32 + dx) as u32, (y as i32 + dy) as u32) < 50);
            if dark {
                edged += 1;
            }
        }
    }
    let total = ((w - 4) * (h - 4)) as f32;
    // Peu de pixels clairs (pas un fond clair), dont une bonne part bordée de noir.
    let bright_share = bright as f32 / total;
    let plausible = bright_share > 0.005 && bright_share < 0.35;
    // Texte clair cerclé de noir, ou texte clair sur un décor chargé (photo, scène de
    // jeu) : dans les deux cas, isoler les pixels clairs aide Tesseract.
    plausible && (edged as f32 > bright as f32 * 0.25 || border_spread(img) > 18.0)
}

/// Écart type des niveaux de gris du bord : faible sur un fond uni, fort sur un décor.
fn border_spread(img: &GrayImage) -> f32 {
    let (w, h) = img.dimensions();
    let mut vals: Vec<f32> = Vec::with_capacity(2 * (w + h) as usize);
    for x in 0..w {
        vals.push(img.get_pixel(x, 0).0[0] as f32);
        vals.push(img.get_pixel(x, h - 1).0[0] as f32);
    }
    for y in 0..h {
        vals.push(img.get_pixel(0, y).0[0] as f32);
        vals.push(img.get_pixel(w - 1, y).0[0] as f32);
    }
    let n = vals.len().max(1) as f32;
    let mean = vals.iter().sum::<f32>() / n;
    (vals.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / n).sqrt()
}

/// Garde seulement les pixels les plus clairs, en noir sur blanc : le contour
/// sombre et le décor disparaissent, il reste les lettres. Même géométrie que [`prepare`].
pub fn bright_text(img: &GrayImage, scale: f32) -> GrayImage {
    let src = scaled(img, scale);
    let max = src.pixels().map(|p| p.0[0]).max().unwrap_or(255);
    let threshold = (max as f32 * 0.78).max(150.0) as u8;
    let mask = GrayImage::from_fn(src.width(), src.height(), |x, y| {
        Luma([if src.get_pixel(x, y).0[0] >= threshold {
            0
        } else {
            255
        }])
    });
    pad(&mask, 255, pad_for(scale))
}

fn pad_for(scale: f32) -> u32 {
    (PAD as f32 * scale.max(1.0)).round() as u32
}

/// Agrandissement (CatmullRom : lettres plus nettes que bilinéaire).
fn scaled(gray: &GrayImage, scale: f32) -> GrayImage {
    if scale <= 1.01 {
        return gray.clone();
    }
    let (w, h) = gray.dimensions();
    imageops::resize(
        gray,
        ((w as f32 * scale).round() as u32).max(1),
        ((h as f32 * scale).round() as u32).max(1),
        imageops::FilterType::CatmullRom,
    )
}

fn pad(img: &GrayImage, value: u8, pad: u32) -> GrayImage {
    let (w, h) = img.dimensions();
    let mut out = GrayImage::from_pixel(w + 2 * pad, h + 2 * pad, Luma([value]));
    imageops::replace(&mut out, img, pad as i64, pad as i64);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_scale_targets_readable_lines_within_budget() {
        assert_eq!(auto_scale(40.0, 400, 100), 1.0, "texte déjà grand");
        assert!((auto_scale(15.0, 400, 100) - 2.0).abs() < 0.01);
        assert_eq!(auto_scale(5.0, 400, 100), 3.0, "plafonné à 3");
        // Plein écran 1080p : agrandissement limité par le budget de pixels.
        let s = auto_scale(10.0, 1920, 1080);
        assert!(s > 1.0 && s < 1.6, "{s}");
    }

    #[test]
    fn prepare_pads_with_background() {
        let mut img = GrayImage::from_pixel(40, 20, Luma([30]));
        img.put_pixel(20, 10, Luma([250]));
        let out = prepare(&img, 2.0);
        assert_eq!(out.dimensions(), (80 + 40, 40 + 40));
        assert_eq!(out.get_pixel(0, 0).0[0], 30, "marge couleur du fond");
    }

    fn outlined(w: u32, h: u32) -> GrayImage {
        // Fond moyen, barres claires bordées de noir (lettres stylisées).
        let mut img = GrayImage::from_pixel(w, h, Luma([120]));
        for k in 0..6 {
            let x0 = 10 + k * 14;
            for y in 8..32 {
                for x in x0..x0 + 8 {
                    let border = !(x0 + 2..x0 + 6).contains(&x) || !(10..30).contains(&y);
                    img.put_pixel(x, y, Luma([if border { 0 } else { 240 }]));
                }
            }
        }
        img
    }

    #[test]
    fn detects_outlined_text_only() {
        assert!(bright_text_likely(&outlined(100, 40)));
        // Texte noir sur blanc, ou blanc sur noir sans contour : pas de seconde lecture.
        let mut plain = GrayImage::from_pixel(100, 40, Luma([255]));
        for x in 10..90 {
            plain.put_pixel(x, 20, Luma([0]));
        }
        assert!(!bright_text_likely(&plain));
        let mut dark = GrayImage::from_pixel(100, 40, Luma([20]));
        for x in 10..90 {
            for y in 15..25 {
                dark.put_pixel(x, y, Luma([230]));
            }
        }
        assert!(!bright_text_likely(&dark));
    }

    #[test]
    fn bright_text_keeps_letters_in_black() {
        let img = outlined(100, 40);
        let out = bright_text(&img, 1.0);
        assert_eq!(out.dimensions(), (120, 60));
        // Intérieur d'une lettre → noir ; contour et fond → blanc.
        assert_eq!(out.get_pixel(10 + 4 + PAD, 20 + PAD).0[0], 0);
        assert_eq!(out.get_pixel(10 + PAD, 20 + PAD).0[0], 255);
        assert_eq!(out.get_pixel(2, 2).0[0], 255);
    }
}
