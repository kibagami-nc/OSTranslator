//! Traitements d'image rapides pour le mode direct : réduction en niveaux de gris,
//! détection des zones modifiées et suivi des blocs déjà traduits (défilement, déplacement).
//!
//! Tout travaille sur une version réduite de la capture (`Gray`), assez petite pour être
//! recalculée à chaque image (15 à 20 fps) sans relancer l'OCR.

use image::RgbaImage;

/// Rectangle en pixels physiques de l'écran capturé.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(&self) -> i32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }

    pub fn area(&self) -> i64 {
        self.w.max(0) as i64 * self.h.max(0) as i64
    }

    pub fn intersects(&self, o: &Rect) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }

    pub fn contains_point(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    pub fn union(&self, o: &Rect) -> Rect {
        let x = self.x.min(o.x);
        let y = self.y.min(o.y);
        Rect::new(
            x,
            y,
            self.right().max(o.right()) - x,
            self.bottom().max(o.bottom()) - y,
        )
    }

    pub fn expand(&self, dx: i32, dy: i32) -> Rect {
        Rect::new(self.x - dx, self.y - dy, self.w + 2 * dx, self.h + 2 * dy)
    }

    pub fn clamp_to(&self, w: u32, h: u32) -> Rect {
        let x0 = self.x.clamp(0, w as i32);
        let y0 = self.y.clamp(0, h as i32);
        let x1 = self.right().clamp(0, w as i32);
        let y1 = self.bottom().clamp(0, h as i32);
        Rect::new(x0, y0, x1 - x0, y1 - y0)
    }

    pub fn translate(&self, dx: i32, dy: i32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, self.w, self.h)
    }
}

/// Image en niveaux de gris réduite d'un facteur `f` (moyenne de blocs f×f).
#[derive(Debug, Clone)]
pub struct Gray {
    pub w: u32,
    pub h: u32,
    /// Facteur de réduction : 1 pixel gris = f×f pixels physiques.
    pub f: u32,
    /// Taille de l'image d'origine, pour vérifier que deux `Gray` sont comparables.
    pub src: (u32, u32),
    pub px: Vec<u8>,
}

/// Facteur de réduction adapté à la largeur de l'écran (≈ 960 colonnes).
pub fn factor_for(width: u32) -> u32 {
    width.div_ceil(960).clamp(1, 4)
}

impl Gray {
    pub fn from_rgba(img: &RgbaImage, f: u32) -> Gray {
        let f = f.max(1);
        let (sw, sh) = img.dimensions();
        let w = sw / f;
        let h = sh / f;
        let raw = img.as_raw();
        let stride = sw as usize * 4;
        let mut px = vec![0u8; w as usize * h as usize];
        let n = f * f;
        // Une ligne d'accumulateurs, remplie ligne source par ligne source (accès mémoire linéaire).
        let mut acc = vec![0u32; w as usize];
        for gy in 0..h as usize {
            acc.iter_mut().for_each(|a| *a = 0);
            for sy in 0..f as usize {
                let row = &raw[(gy * f as usize + sy) * stride..][..stride];
                for (gx, a) in acc.iter_mut().enumerate() {
                    let base = gx * f as usize * 4;
                    for sx in 0..f as usize {
                        let p = &row[base + sx * 4..base + sx * 4 + 3];
                        *a += (p[0] as u32 * 77 + p[1] as u32 * 150 + p[2] as u32 * 29) >> 8;
                    }
                }
            }
            let out = &mut px[gy * w as usize..][..w as usize];
            for (o, a) in out.iter_mut().zip(&acc) {
                *o = (a / n) as u8;
            }
        }
        Gray {
            w,
            h,
            f,
            src: (sw, sh),
            px,
        }
    }

    #[inline]
    fn at(&self, x: i32, y: i32) -> u8 {
        self.px[y as usize * self.w as usize + x as usize]
    }

    pub fn same_geometry(&self, o: &Gray) -> bool {
        self.w == o.w && self.h == o.h && self.f == o.f
    }

    /// Rectangle physique → rectangle en coordonnées réduites, borné à l'image.
    fn to_gray_rect(&self, r: &Rect) -> Rect {
        let f = self.f as i32;
        let x0 = (r.x.div_euclid(f)).clamp(0, self.w as i32);
        let y0 = (r.y.div_euclid(f)).clamp(0, self.h as i32);
        let x1 = ((r.right() + f - 1).div_euclid(f)).clamp(0, self.w as i32);
        let y1 = ((r.bottom() + f - 1).div_euclid(f)).clamp(0, self.h as i32);
        Rect::new(x0, y0, x1 - x0, y1 - y0)
    }
}

/// Écart de luminance à partir duquel un pixel réduit est considéré modifié.
const PIXEL_DELTA: u8 = 24;
/// Côté d'une cellule de la grille de changement, en pixels réduits.
const CELL: u32 = 12;
/// Nombre de pixels modifiés pour qu'une cellule soit « sale » (filtre le bruit isolé).
const CELL_MIN_PIXELS: u32 = 3;

/// Grille des cellules modifiées entre deux images de même géométrie.
/// Les cellules dont le centre tombe dans `mask` (rectangles physiques) sont ignorées.
pub struct DiffGrid {
    pub cols: u32,
    pub rows: u32,
    /// Côté d'une cellule en pixels physiques.
    pub cell_px: u32,
    pub dirty: Vec<bool>,
}

impl DiffGrid {
    pub fn compute(a: &Gray, b: &Gray, mask: &[Rect]) -> Option<DiffGrid> {
        if !a.same_geometry(b) || a.w == 0 || a.h == 0 {
            return None;
        }
        let cols = a.w.div_ceil(CELL);
        let rows = a.h.div_ceil(CELL);
        let cell_px = CELL * a.f;
        let mut counts = vec![0u32; (cols * rows) as usize];
        let w = a.w as usize;
        for y in 0..a.h as usize {
            let ra = &a.px[y * w..][..w];
            let rb = &b.px[y * w..][..w];
            let crow = (y as u32 / CELL * cols) as usize;
            for (x, (pa, pb)) in ra.iter().zip(rb).enumerate() {
                if pa.abs_diff(*pb) > PIXEL_DELTA {
                    counts[crow + x / CELL as usize] += 1;
                }
            }
        }
        let mut dirty: Vec<bool> = counts.iter().map(|c| *c >= CELL_MIN_PIXELS).collect();
        if !mask.is_empty() {
            for cy in 0..rows {
                for cx in 0..cols {
                    let i = (cy * cols + cx) as usize;
                    if !dirty[i] {
                        continue;
                    }
                    let px = (cx * cell_px + cell_px / 2) as i32;
                    let py = (cy * cell_px + cell_px / 2) as i32;
                    if mask.iter().any(|m| m.contains_point(px, py)) {
                        dirty[i] = false;
                    }
                }
            }
        }
        Some(DiffGrid {
            cols,
            rows,
            cell_px,
            dirty,
        })
    }

    #[cfg(test)]
    pub fn any(&self) -> bool {
        self.dirty.iter().any(|d| *d)
    }

    /// Zones modifiées : composantes connexes (8-voisinage) des cellules sales,
    /// en rectangles physiques, les zones proches fusionnées.
    pub fn regions(&self) -> Vec<Rect> {
        let (cols, rows) = (self.cols as i32, self.rows as i32);
        let mut seen = vec![false; self.dirty.len()];
        let mut out = Vec::new();
        let mut stack = Vec::new();
        for start in 0..self.dirty.len() {
            if !self.dirty[start] || seen[start] {
                continue;
            }
            seen[start] = true;
            stack.push(start);
            let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
            while let Some(i) = stack.pop() {
                let cx = i as i32 % cols;
                let cy = i as i32 / cols;
                x0 = x0.min(cx);
                y0 = y0.min(cy);
                x1 = x1.max(cx);
                y1 = y1.max(cy);
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        let (nx, ny) = (cx + dx, cy + dy);
                        if nx < 0 || ny < 0 || nx >= cols || ny >= rows {
                            continue;
                        }
                        let j = (ny * cols + nx) as usize;
                        if self.dirty[j] && !seen[j] {
                            seen[j] = true;
                            stack.push(j);
                        }
                    }
                }
            }
            let c = self.cell_px as i32;
            out.push(Rect::new(
                x0 * c,
                y0 * c,
                (x1 - x0 + 1) * c,
                (y1 - y0 + 1) * c,
            ));
        }
        merge_rects(out, self.cell_px as i32)
    }
}

/// Fusionne les rectangles qui se chevauchent ou sont à moins de `gap` pixels.
pub fn merge_rects(mut rects: Vec<Rect>, gap: i32) -> Vec<Rect> {
    loop {
        let mut merged = false;
        'outer: for i in 0..rects.len() {
            for j in i + 1..rects.len() {
                if rects[i].expand(gap, gap).intersects(&rects[j]) {
                    let u = rects[i].union(&rects[j]);
                    rects[i] = u;
                    rects.swap_remove(j);
                    merged = true;
                    break 'outer;
                }
            }
        }
        if !merged {
            return rects;
        }
    }
}

/// Zones à relire par l'OCR : les zones modifiées, élargies pour englober en entier
/// les blocs existants qu'elles touchent (un paragraphe n'est jamais coupé en deux).
pub fn plan_crops(dirty: &[Rect], blocks: &[Rect], width: u32, height: u32) -> Vec<Rect> {
    const PAD: i32 = 16;
    let mut crops: Vec<Rect> = dirty.iter().map(|r| r.expand(PAD, PAD)).collect();
    loop {
        let mut grown = false;
        for c in crops.iter_mut() {
            for b in blocks {
                if c.intersects(b) {
                    let u = c.union(&b.expand(PAD / 2, PAD / 2));
                    if u != *c {
                        *c = u;
                        grown = true;
                    }
                }
            }
        }
        let before = crops.len();
        crops = merge_rects(crops, 0);
        if !grown && crops.len() == before {
            break;
        }
    }
    crops
        .into_iter()
        .map(|c| c.clamp_to(width, height))
        .filter(|c| c.w >= 8 && c.h >= 8)
        .collect()
}

/// Empreinte d'un bloc de texte, pour le retrouver dans les images suivantes.
#[derive(Debug, Clone)]
pub struct Template {
    /// Points échantillonnés : (x, y) relatifs à l'origine, en pixels réduits, et luminance.
    pts: Vec<(i16, i16, u8)>,
    /// Origine dans l'image réduite au moment de la lecture.
    gx: i32,
    gy: i32,
    gw: i32,
    gh: i32,
    f: u32,
    /// Contraste moyen (écart à la moyenne) : 0 pour une zone unie, impossible à suivre.
    energy: f32,
}

/// Nombre maximal de points comparés par bloc et par position testée.
const MAX_POINTS: usize = 900;

/// Résultat du suivi d'un bloc dans une nouvelle image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Track {
    /// Toujours là, au décalage donné (pixels physiques depuis la lecture OCR).
    At(i32, i32),
    /// Introuvable : le texte a changé ou disparu.
    Lost,
}

impl Template {
    pub fn capture(g: &Gray, r: &Rect) -> Option<Template> {
        let gr = g.to_gray_rect(r);
        if gr.w < 2 || gr.h < 2 {
            return None;
        }
        let area = (gr.w * gr.h) as usize;
        let step = ((area as f32 / MAX_POINTS as f32).sqrt().ceil() as i32).max(1);
        let mut pts = Vec::with_capacity(area / (step * step) as usize + 1);
        let mut sum = 0u64;
        let mut y = 0;
        while y < gr.h {
            let mut x = 0;
            while x < gr.w {
                let v = g.at(gr.x + x, gr.y + y);
                sum += v as u64;
                pts.push((x as i16, y as i16, v));
                x += step;
            }
            y += step;
        }
        let mean = sum as f32 / pts.len() as f32;
        let energy = pts.iter().map(|p| (p.2 as f32 - mean).abs()).sum::<f32>() / pts.len() as f32;
        Some(Template {
            pts,
            gx: gr.x,
            gy: gr.y,
            gw: gr.w,
            gh: gr.h,
            f: g.f,
            energy,
        })
    }

    /// Un bloc trop uniforme ne peut pas être suivi (aucun relief à retrouver).
    pub fn trackable(&self) -> bool {
        self.energy >= 6.0
    }

    /// Écart moyen toléré pour considérer que c'est le même texte. Large, car un défilement
    /// qui n'est pas multiple du facteur de réduction change légèrement les valeurs.
    fn threshold(&self) -> f32 {
        (self.energy * 0.45).max(5.0)
    }

    /// Écart moyen absolu entre l'empreinte et l'image au décalage (dx, dy) en pixels réduits.
    /// S'arrête dès que `limit` est dépassé.
    fn mad(&self, g: &Gray, dx: i32, dy: i32, limit: f32) -> f32 {
        let x0 = self.gx + dx;
        let y0 = self.gy + dy;
        if x0 < 0 || y0 < 0 || x0 + self.gw > g.w as i32 || y0 + self.gh > g.h as i32 {
            return f32::INFINITY;
        }
        let n = self.pts.len() as f32;
        let max_sum = (limit * n) as u32;
        let mut sum = 0u32;
        for (i, &(px, py, v)) in self.pts.iter().enumerate() {
            sum += g.at(x0 + px as i32, y0 + py as i32).abs_diff(v) as u32;
            if sum > max_sum && i % 32 == 31 {
                return f32::INFINITY;
            }
        }
        sum as f32 / n
    }

    /// Cherche le meilleur décalage sur un axe autour de `base`.
    fn search_axis(
        &self,
        g: &Gray,
        base: (i32, i32),
        radius: i32,
        vertical: bool,
    ) -> (f32, i32, i32) {
        let at = |d: i32| {
            if vertical {
                (base.0, base.1 + d)
            } else {
                (base.0 + d, base.1)
            }
        };
        let mut best = (f32::INFINITY, base.0, base.1);
        let mut limit = self.threshold() * 2.0;
        let mut d = -radius;
        while d <= radius {
            let (x, y) = at(d);
            let m = self.mad(g, x, y, limit);
            if m < best.0 {
                best = (m, x, y);
                limit = limit.min(m * 1.5 + 1.0);
            }
            d += 1;
        }
        best
    }

    /// Retrouve le bloc dans `g`. `offset` : décalage connu (pixels physiques),
    /// `hint` : décalage d'un autre bloc à essayer d'abord (défilement global),
    /// `radius` : recherche maximale autour du décalage connu, en pixels physiques.
    pub fn track(
        &self,
        g: &Gray,
        offset: (i32, i32),
        hint: Option<(i32, i32)>,
        radius: i32,
    ) -> Track {
        if g.f != self.f {
            return Track::Lost;
        }
        let f = self.f as i32;
        let thr = self.threshold();
        let to_gray = |o: (i32, i32)| (o.0.div_euclid(f), o.1.div_euclid(f));
        let base = to_gray(offset);
        if self.mad(g, base.0, base.1, thr) <= thr {
            return Track::At(offset.0, offset.1);
        }
        if !self.trackable() {
            return Track::Lost;
        }
        if let Some(h) = hint {
            let hg = to_gray(h);
            if self.mad(g, hg.0, hg.1, thr) <= thr {
                return Track::At(h.0, h.1);
            }
        }
        let r = (radius / f).max(2);
        for vertical in [true, false] {
            let (m, x, y) = self.search_axis(g, base, r, vertical);
            if m <= thr {
                return Track::At(x * f, y * f);
            }
        }
        Track::Lost
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    /// Fond clair avec des « glyphes » pseudo-aléatoires sombres dans `r`.
    fn draw_text(img: &mut RgbaImage, r: Rect, seed: u32) {
        let mut s = seed.wrapping_mul(2654435761).max(1);
        let mut x = r.x;
        while x + 6 < r.right() {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            let gw = 3 + (s % 6) as i32;
            let gh = r.h / 2 + (s >> 8) as i32 % (r.h / 2).max(1);
            let top = r.bottom() - gh;
            for yy in top..r.bottom() {
                for xx in x..(x + gw).min(r.right()) {
                    // Glyphe creux par endroits, comme une vraie lettre (pas un pavé uni).
                    let hole = (yy - top) % 7 == 3 && xx > x && xx < x + gw - 1;
                    if !hole {
                        img.put_pixel(xx as u32, yy as u32, Rgba([20, 20, 20, 255]));
                    }
                }
            }
            x += gw + 2 + (s >> 16) as i32 % 4;
        }
    }

    fn blank(w: u32, h: u32) -> RgbaImage {
        RgbaImage::from_pixel(w, h, Rgba([235, 235, 235, 255]))
    }

    #[test]
    fn gray_downscales_with_box_average() {
        let mut img = blank(8, 4);
        img.put_pixel(0, 0, Rgba([0, 0, 0, 255]));
        let g = Gray::from_rgba(&img, 2);
        assert_eq!((g.w, g.h), (4, 2));
        // 3 pixels à ~234 + 1 à 0 → ~175.
        assert!((170..=180).contains(&g.px[0]), "{}", g.px[0]);
        assert!(g.px[1] > 225);
        assert_eq!(factor_for(1920), 2);
        assert_eq!(factor_for(800), 1);
        assert_eq!(factor_for(3840), 4);
    }

    #[test]
    fn identical_frames_have_no_dirty_region() {
        let mut img = blank(640, 360);
        draw_text(&mut img, Rect::new(40, 40, 300, 24), 1);
        let a = Gray::from_rgba(&img, 2);
        let grid = DiffGrid::compute(&a, &a.clone(), &[]).unwrap();
        assert!(!grid.any());
        assert!(grid.regions().is_empty());
    }

    #[test]
    fn dirty_regions_cover_changed_text_only() {
        let mut a = blank(1280, 720);
        draw_text(&mut a, Rect::new(40, 40, 300, 24), 1);
        let mut b = a.clone();
        draw_text(&mut b, Rect::new(600, 500, 400, 30), 7);
        let ga = Gray::from_rgba(&a, 2);
        let gb = Gray::from_rgba(&b, 2);
        let regions = DiffGrid::compute(&ga, &gb, &[]).unwrap().regions();
        assert_eq!(regions.len(), 1, "{regions:?}");
        let r = regions[0];
        assert!(
            r.contains_point(610, 515) && r.contains_point(990, 520),
            "{r:?}"
        );
        assert!(!r.contains_point(100, 50));
        assert!(r.w < 500 && r.h < 80, "zone trop large : {r:?}");

        // Masquée (zone couverte par l'overlay en mode hide) : rien à signaler.
        let masked = DiffGrid::compute(&ga, &gb, &[Rect::new(560, 470, 480, 90)]).unwrap();
        assert!(!masked.any());
    }

    #[test]
    fn crops_swallow_touched_blocks_and_merge() {
        let blocks = [Rect::new(100, 100, 400, 60), Rect::new(100, 600, 300, 30)];
        // Une modification au bout du premier paragraphe : on relit tout le paragraphe.
        let crops = plan_crops(&[Rect::new(450, 120, 30, 20)], &blocks, 1920, 1080);
        assert_eq!(crops.len(), 1);
        let c = crops[0];
        assert!(
            c.x <= 100 && c.right() >= 500 && c.y <= 100 && c.bottom() >= 160,
            "{c:?}"
        );
        assert!(
            c.bottom() < 600,
            "le second bloc ne doit pas être inclus : {c:?}"
        );

        // Deux zones qui se rejoignent via un bloc sont fusionnées.
        let crops = plan_crops(
            &[Rect::new(110, 105, 20, 20), Rect::new(470, 140, 20, 15)],
            &blocks,
            1920,
            1080,
        );
        assert_eq!(crops.len(), 1, "{crops:?}");

        // Bornée à l'écran.
        let crops = plan_crops(&[Rect::new(1900, 1070, 40, 40)], &[], 1920, 1080);
        assert!(
            crops
                .iter()
                .all(|c| c.right() <= 1920 && c.bottom() <= 1080)
        );
    }

    #[test]
    fn template_follows_vertical_scroll() {
        let r = Rect::new(200, 300, 420, 28);
        let mut a = blank(1280, 720);
        draw_text(&mut a, r, 3);
        draw_text(&mut a, Rect::new(200, 360, 380, 28), 4);
        let t = Template::capture(&Gray::from_rgba(&a, 2), &r).unwrap();
        assert!(t.trackable());

        // Même image : le bloc n'a pas bougé.
        assert_eq!(
            t.track(&Gray::from_rgba(&a, 2), (0, 0), None, 160),
            Track::At(0, 0)
        );

        // Défilement de 87 px vers le haut.
        let mut b = blank(1280, 720);
        draw_text(&mut b, r.translate(0, -87), 3);
        draw_text(&mut b, Rect::new(200, 360 - 87, 380, 28), 4);
        match t.track(&Gray::from_rgba(&b, 2), (0, 0), None, 160) {
            Track::At(dx, dy) => {
                assert_eq!(dx, 0);
                assert!((dy + 87).abs() <= 2, "décalage {dy}");
            }
            Track::Lost => panic!("bloc perdu après défilement"),
        }
    }

    #[test]
    fn template_follows_horizontal_move_and_uses_hint() {
        let r = Rect::new(300, 200, 360, 26);
        let mut a = blank(1280, 720);
        draw_text(&mut a, r, 11);
        let t = Template::capture(&Gray::from_rgba(&a, 2), &r).unwrap();
        let mut b = blank(1280, 720);
        draw_text(&mut b, r.translate(-120, 0), 11);
        let g = Gray::from_rgba(&b, 2);
        assert!(
            matches!(t.track(&g, (0, 0), None, 160), Track::At(dx, 0) if (dx + 120).abs() <= 2)
        );
        // Avec l'indice du défilement global, trouvé même hors du rayon de recherche.
        assert_eq!(t.track(&g, (0, 0), Some((-120, 0)), 20), Track::At(-120, 0));
    }

    #[test]
    fn template_is_lost_when_text_changes() {
        let r = Rect::new(200, 300, 420, 28);
        let mut a = blank(1280, 720);
        draw_text(&mut a, r, 3);
        let t = Template::capture(&Gray::from_rgba(&a, 2), &r).unwrap();
        let mut b = blank(1280, 720);
        draw_text(&mut b, r, 99);
        assert_eq!(
            t.track(&Gray::from_rgba(&b, 2), (0, 0), None, 160),
            Track::Lost
        );
        // Texte effacé.
        assert_eq!(
            t.track(&Gray::from_rgba(&blank(1280, 720), 2), (0, 0), None, 160),
            Track::Lost
        );
    }
}

#[cfg(test)]
mod perf {
    use super::*;
    use image::Rgba;

    /// `cargo test --release perf -- --ignored --nocapture` : coût par image du mode direct.
    #[test]
    #[ignore]
    fn cost_per_frame() {
        for (w, h) in [(1920u32, 1080u32), (2560, 1440), (3840, 2160)] {
            let a = RgbaImage::from_fn(w, h, |x, y| {
                Rgba([(x ^ y) as u8, (x * 3) as u8, y as u8, 255])
            });
            let mut b = a.clone();
            for y in 400..440 {
                for x in 300..900 {
                    b.put_pixel(x, y, Rgba([0, 0, 0, 255]));
                }
            }
            let f = factor_for(w);
            let n = 30;
            let t0 = std::time::Instant::now();
            let mut ga = Gray::from_rgba(&a, f);
            for _ in 0..n {
                ga = Gray::from_rgba(&a, f);
            }
            let t_gray = t0.elapsed() / n;
            let gb = Gray::from_rgba(&b, f);
            let t1 = std::time::Instant::now();
            let mut regions = Vec::new();
            for _ in 0..n {
                regions = DiffGrid::compute(&ga, &gb, &[]).unwrap().regions();
            }
            let t_diff = t1.elapsed() / n;
            let tpl: Vec<Template> = (0..20)
                .map(|i| Template::capture(&ga, &Rect::new(100, 40 + i * 50, 500, 30)).unwrap())
                .collect();
            let t2 = std::time::Instant::now();
            for t in &tpl {
                let _ = t.track(&gb, (0, 37), None, 240);
            }
            let t_track = t2.elapsed();
            eprintln!(
                "{w}x{h} f={f} : gris {t_gray:?}, diff {t_diff:?} ({} zone), suivi pire cas 20 blocs {t_track:?}",
                regions.len()
            );
        }
    }
}
