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

    /// Marque `r` (pixels physiques) comme inconnu : damier noir et blanc, qui diffère
    /// de n'importe quelle image sur au moins un pixel sur deux : relu à coup sûr.
    pub fn mark_unknown(&mut self, r: &Rect) {
        let gr = self.to_gray_rect(r);
        let w = self.w as usize;
        for y in gr.y..gr.bottom() {
            for x in gr.x..gr.right() {
                self.px[y as usize * w + x as usize] = if (x + y) % 2 == 0 { 0 } else { 255 };
            }
        }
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

/// Hauteur minimale d'une bande lue par un Tesseract séparé, en pixels physiques.
pub const MIN_BAND: i32 = 120;
/// Écart de luminance entre deux pixels réduits voisins qui marque un contour.
const EDGE_DELTA: u8 = 16;
/// Hauteur minimale d'une gouttière, en pixels réduits (1 de marge de chaque côté).
const MIN_GUTTER: i32 = 3;

/// Découpe `r` (pixels physiques) en bandes horizontales lisibles séparément, pour lancer
/// un Tesseract par bande. Les coupes passent uniquement par des « gouttières » : rangées
/// de pixels unies sur toute la largeur, une ligne de texte n'est donc jamais coupée.
///
/// Vise `n` bandes de hauteurs comparables (au moins `MIN_BAND`) et préfère, autour de
/// chaque coupe idéale, la gouttière la plus haute (l'espace entre deux paragraphes plutôt
/// qu'entre deux lignes). Sans gouttière convenable, `r` est rendu tel quel. Les bandes
/// voisines se recouvrent dans la gouttière, qui ne contient aucun texte : chacune garde
/// un peu de marge autour de ses lignes.
pub fn split_bands(g: &Gray, r: &Rect, n: usize) -> Vec<Rect> {
    let n = n.min((r.h / MIN_BAND).max(1) as usize);
    let gr = g.to_gray_rect(r);
    if n < 2 || gr.w < 2 || gr.h < 2 * MIN_GUTTER {
        return vec![*r];
    }
    let f = g.f as i32;
    let cols = (gr.w - 1) as usize;
    let edge = |x: i32, y: i32| g.at(x, y).abs_diff(g.at(x + 1, y)) > EDGE_DELTA;

    // Colonnes où un contour traverse presque toute la zone : bordure de fenêtre, séparateur
    // vertical, bord d'une barre latérale. Aucune ligne de texte n'est aussi haute.
    let mut counts = vec![0i32; cols];
    for y in gr.y..gr.bottom() {
        for (i, c) in counts.iter_mut().enumerate() {
            if edge(gr.x + i as i32, y) {
                *c += 1;
            }
        }
    }
    let structure: Vec<bool> = counts.iter().map(|c| *c * 5 >= gr.h * 4).collect();
    let gutter = |y: i32| (0..cols).all(|i| structure[i] || !edge(gr.x + i as i32, y));

    // Gouttières : suites de rangées unies, (début, fin exclue) en pixels réduits.
    let mut runs: Vec<(i32, i32)> = Vec::new();
    let mut start = None;
    for y in gr.y..=gr.bottom() {
        match (y < gr.bottom() && gutter(y), start) {
            (true, None) => start = Some(y),
            (false, Some(s)) => {
                if y - s >= MIN_GUTTER {
                    runs.push((s, y));
                }
                start = None;
            }
            _ => {}
        }
    }

    // Coupe k : la gouttière la plus haute dans une fenêtre d'une demi-bande autour de la
    // position idéale, en gardant au moins `MIN_BAND` de part et d'autre.
    let band = r.h as f32 / n as f32;
    let mut cuts: Vec<(i32, i32)> = Vec::new();
    let mut last = r.y;
    for k in 1..n {
        let target = r.y as f32 + band * k as f32;
        let best = runs
            .iter()
            .map(|&(s, e)| (s, e, (s + e) * f / 2))
            .filter(|&(_, _, mid)| {
                mid - last >= MIN_BAND
                    && r.bottom() - mid >= MIN_BAND
                    && (mid as f32 - target).abs() <= band / 2.0
            })
            .max_by(|a, b| {
                (a.1 - a.0).cmp(&(b.1 - b.0)).then_with(|| {
                    let da = (a.2 as f32 - target).abs();
                    let db = (b.2 as f32 - target).abs();
                    db.total_cmp(&da)
                })
            });
        if let Some((s, e, mid)) = best {
            cuts.push((s, e));
            last = mid;
        }
    }

    let mut bands = Vec::with_capacity(cuts.len() + 1);
    let mut top = r.y;
    for (s, e) in cuts {
        // La bande du haut s'arrête avant la dernière rangée de la gouttière, celle du bas
        // commence après la première : une rangée de marge contre les contours estompés.
        bands.push(Rect::new(r.x, top, r.w, (e - 1) * f - top));
        top = (s + 1) * f;
    }
    bands.push(Rect::new(r.x, top, r.w, r.bottom() - top));
    bands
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

/// Côté d'une vignette pour l'estimation du défilement, en pixels physiques : de quoi
/// contenir quelques lettres, assez pour qu'elle ne se retrouve pas n'importe où.
const PATCH_PX: i32 = 32;
/// Vignettes comparées au plus par image.
const MAX_PATCHES: usize = 10;
/// Vignettes qui doivent s'accorder sur un même décalage pour l'accepter.
const MIN_AGREE: usize = 3;
/// Relief minimal d'une vignette (écart moyen entre pixels voisins, sur chaque axe) :
/// une zone unie ou un simple trait horizontal se retrouvent à plusieurs endroits.
const MIN_TEXTURE: f32 = 6.0;

/// Décalage global estimé entre deux images (défilement, fenêtre déplacée).
#[derive(Debug, Clone)]
pub struct Shift {
    /// Décalage en pixels physiques.
    pub dx: i32,
    pub dy: i32,
    /// Vignettes d'accord, en pixels physiques, dans la première image.
    pub patches: Vec<Rect>,
}

/// Table des sommes du masque (pixels réduits) : un rectangle entier testé en temps constant.
struct MaskTable {
    w: i32,
    h: i32,
    sums: Vec<u32>,
}

impl MaskTable {
    fn new(g: &Gray, mask: &[Rect]) -> MaskTable {
        let (w, h) = (g.w as usize, g.h as usize);
        let mut m = vec![0u8; w * h];
        for r in mask {
            let gr = g.to_gray_rect(r);
            for y in gr.y..gr.bottom() {
                m[y as usize * w + gr.x as usize..][..gr.w as usize].fill(1);
            }
        }
        let mut sums = vec![0u32; (w + 1) * (h + 1)];
        for y in 0..h {
            let mut row = 0u32;
            for x in 0..w {
                row += m[y * w + x] as u32;
                sums[(y + 1) * (w + 1) + x + 1] = sums[y * (w + 1) + x + 1] + row;
            }
        }
        MaskTable {
            w: w as i32,
            h: h as i32,
            sums,
        }
    }

    /// Carré de côté `s` en (x, y) entièrement dans l'image et hors du masque.
    fn free(&self, x: i32, y: i32, s: i32) -> bool {
        if x < 0 || y < 0 || x + s > self.w || y + s > self.h {
            return false;
        }
        let at = |x: i32, y: i32| self.sums[(y * (self.w + 1) + x) as usize];
        at(x + s, y + s) + at(x, y) == at(x + s, y) + at(x, y + s)
    }
}

/// Image réduite de moitié (moyenne 2×2), pour une première recherche grossière.
fn half(g: &Gray) -> Gray {
    let (w, h) = (g.w / 2, g.h / 2);
    let mut px = Vec::with_capacity(w as usize * h as usize);
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let s = g.at(2 * x, 2 * y) as u32
                + g.at(2 * x + 1, 2 * y) as u32
                + g.at(2 * x, 2 * y + 1) as u32
                + g.at(2 * x + 1, 2 * y + 1) as u32;
            px.push((s / 4) as u8);
        }
    }
    Gray {
        w,
        h,
        f: g.f * 2,
        src: g.src,
        px,
    }
}

/// Somme des écarts entre le carré `s`×`s` de `a` en (x, y) et celui de `b` décalé de
/// (dx, dy). `u32::MAX` dès que `limit` est dépassé (vérifié à chaque rangée).
#[allow(clippy::too_many_arguments)]
fn patch_sad(a: &Gray, b: &Gray, x: i32, y: i32, s: i32, dx: i32, dy: i32, limit: u32) -> u32 {
    let w = a.w as usize;
    let mut sum = 0u32;
    for r in 0..s {
        let ra = &a.px[(y + r) as usize * w + x as usize..][..s as usize];
        let rb = &b.px[(y + dy + r) as usize * w + (x + dx) as usize..][..s as usize];
        sum += ra
            .iter()
            .zip(rb)
            .map(|(p, q)| p.abs_diff(*q) as u32)
            .sum::<u32>();
        if sum > limit {
            return u32::MAX;
        }
    }
    sum
}

/// Relief d'une vignette (pixels réduits) : le plus faible des écarts moyens entre
/// voisins, horizontalement et verticalement.
fn texture(g: &Gray, x: i32, y: i32, ps: i32) -> f32 {
    let (mut gx, mut gy) = (0u32, 0u32);
    for j in 0..ps {
        for i in 0..ps {
            let v = g.at(x + i, y + j);
            if i + 1 < ps {
                gx += v.abs_diff(g.at(x + i + 1, y + j)) as u32;
            }
            if j + 1 < ps {
                gy += v.abs_diff(g.at(x + i, y + j + 1)) as u32;
            }
        }
    }
    gx.min(gy) as f32 / (ps * (ps - 1)) as f32
}

/// Vignette d'une image d'origine : luminance de ses pixels physiques.
struct Patch {
    rect: Rect,
    luma: Vec<u8>,
    /// Seuil d'écart moyen pour la considérer retrouvée.
    thr: f32,
}

#[inline]
fn luma_at(raw: &[u8], i: usize) -> u8 {
    ((raw[i] as u32 * 77 + raw[i + 1] as u32 * 150 + raw[i + 2] as u32 * 29) >> 8) as u8
}

impl Patch {
    fn new(img: &RgbaImage, rect: Rect) -> Patch {
        let raw = img.as_raw();
        let stride = img.width() as usize * 4;
        let mut luma = Vec::with_capacity(rect.area() as usize);
        for y in rect.y..rect.bottom() {
            for x in rect.x..rect.right() {
                luma.push(luma_at(raw, y as usize * stride + x as usize * 4));
            }
        }
        let mean = luma.iter().map(|v| *v as f32).sum::<f32>() / luma.len() as f32;
        let energy = luma.iter().map(|v| (*v as f32 - mean).abs()).sum::<f32>() / luma.len() as f32;
        // Un défilement recopie les pixels tels quels : à la bonne position l'écart est
        // presque nul, ailleurs il est de l'ordre du contraste de la vignette.
        Patch {
            rect,
            luma,
            thr: (energy * 0.2).max(4.0),
        }
    }

    /// Somme des écarts avec `img` au décalage physique (dx, dy), ou `u32::MAX` au-delà
    /// de `limit` (vérifié à chaque rangée). La position doit être dans l'image.
    fn sad(&self, img: &RgbaImage, dx: i32, dy: i32, limit: u32) -> u32 {
        let raw = img.as_raw();
        let stride = img.width() as usize * 4;
        let w = self.rect.w as usize;
        let mut sum = 0u32;
        for (j, row) in self.luma.chunks_exact(w).enumerate() {
            let base =
                (self.rect.y + dy) as usize * stride + j * stride + (self.rect.x + dx) as usize * 4;
            for (i, v) in row.iter().enumerate() {
                sum += luma_at(raw, base + i * 4).abs_diff(*v) as u32;
            }
            if sum > limit {
                return u32::MAX;
            }
        }
        sum
    }

    fn limit(&self) -> u32 {
        (self.thr * self.luma.len() as f32) as u32
    }
}

/// Images comparées par l'estimation du défilement.
struct Frames<'a> {
    a: &'a Gray,
    b: &'a Gray,
    ha: Gray,
    hb: Gray,
    ib: &'a RgbaImage,
    table: MaskTable,
    /// Côté des vignettes, en pixels réduits.
    ps: i32,
}

impl Frames<'_> {
    /// Décalage physique (dx, dy) possible pour la vignette `p` : arrivée dans l'image et
    /// hors du masque (l'overlay ne doit jamais se retrouver lui-même).
    fn allowed(&self, p: &Patch, dx: i32, dy: i32) -> bool {
        let f = self.a.f as i32;
        let r = p.rect.translate(dx, dy);
        r.x >= 0
            && r.y >= 0
            && r.right() <= self.ib.width() as i32
            && r.bottom() <= self.ib.height() as i32
            && self
                .table
                .free(r.x.div_euclid(f), r.y.div_euclid(f), self.ps + 1)
    }

    /// Écart moyen de la vignette au décalage (dx, dy), s'il est sous son seuil.
    fn matches(&self, p: &Patch, dx: i32, dy: i32) -> bool {
        self.allowed(p, dx, dy) && p.sad(self.ib, dx, dy, p.limit()) <= p.limit()
    }

    /// Cherche la vignette de `a` en (x, y) (pixels réduits) dans `b`, à au plus `r` pixels
    /// réduits. Recherche grossière sur les images réduites de moitié (sauf vignettes trop
    /// petites, cherchées directement), affinage en pixels réduits autour des meilleures
    /// positions, puis vérification en pixels physiques. Rend le décalage physique.
    fn search(&self, p: &Patch, x: i32, y: i32, r: i32) -> Option<(i32, i32)> {
        let (a, b) = (self.a, self.b);
        let f = a.f as i32;
        let ps = self.ps;
        let mut cands: Vec<(i32, i32)> = Vec::new();
        if ps >= 10 {
            let (ha, hb) = (&self.ha, &self.hb);
            let (cx, cy, cs) = (x / 2, y / 2, ps / 2);
            let coarse = top_positions((ha, hb), (cx, cy), cs, r / 2 + 1, |dx, dy| {
                self.table.free(x + 2 * dx, y + 2 * dy, ps)
                    && cx + dx + cs <= hb.w as i32
                    && cy + dy + cs <= hb.h as i32
            });
            for (cdx, cdy) in coarse {
                // Affinage en pixels réduits : la meilleure position à ±2 près.
                let mut fine: Option<(u32, i32, i32)> = None;
                for ey in -2..=2 {
                    for ex in -2..=2 {
                        let (dx, dy) = (2 * cdx + ex, 2 * cdy + ey);
                        if !self.table.free(x + dx, y + dy, ps) {
                            continue;
                        }
                        let lim = fine.map_or(u32::MAX - 1, |f| f.0);
                        let s = patch_sad(a, b, x, y, ps, dx, dy, lim);
                        if s != u32::MAX && fine.is_none_or(|f| s < f.0) {
                            fine = Some((s, dx, dy));
                        }
                    }
                }
                cands.extend(fine.map(|f| (f.1, f.2)));
            }
        } else {
            cands = top_positions((a, b), (x, y), ps, r, |dx, dy| {
                self.table.free(x + dx, y + dy, ps)
            });
        }
        let mut found: Option<(u32, i32, i32)> = None;
        for (gdx, gdy) in cands {
            // Pixels physiques : à un pixel réduit près (défilement non multiple de `f`).
            for ey in -f..=f {
                for ex in -f..=f {
                    let (dx, dy) = (gdx * f + ex, gdy * f + ey);
                    if !self.allowed(p, dx, dy) {
                        continue;
                    }
                    let lim = found.map_or(p.limit(), |f| f.0);
                    let s = p.sad(self.ib, dx, dy, lim);
                    if s <= lim && found.is_none_or(|f| s < f.0) {
                        found = Some((s, dx, dy));
                    }
                }
            }
        }
        found.map(|f| (f.1, f.2))
    }
}

/// Les quelques meilleures positions (distinctes d'au moins 2) du carré `s`×`s` de `a` en
/// (x, y) dans `b`, à au plus `r` pixels, parmi celles que `allowed` accepte.
fn top_positions(
    (a, b): (&Gray, &Gray),
    (x, y): (i32, i32),
    s: i32,
    r: i32,
    allowed: impl Fn(i32, i32) -> bool,
) -> Vec<(i32, i32)> {
    const KEEP: usize = 4;
    let mut best: Vec<(u32, i32, i32)> = Vec::with_capacity(KEEP + 1);
    let mut limit = u32::MAX - 1;
    for dy in -r..=r {
        for dx in -r..=r {
            if !allowed(dx, dy) {
                continue;
            }
            let sum = patch_sad(a, b, x, y, s, dx, dy, limit);
            if sum == u32::MAX {
                continue;
            }
            if let Some(i) = best
                .iter()
                .position(|c| (c.1 - dx).abs() < 2 && (c.2 - dy).abs() < 2)
            {
                if sum < best[i].0 {
                    best[i] = (sum, dx, dy);
                }
            } else {
                best.push((sum, dx, dy));
            }
            best.sort_by_key(|c| c.0);
            best.truncate(KEEP);
            if best.len() == KEEP {
                limit = best[KEEP - 1].0;
            }
        }
    }
    best.into_iter().map(|c| (c.1, c.2)).collect()
}

/// Estime le décalage global de `ia` vers `ib` (images d'origine de même taille, `a` et
/// `b` leurs versions réduites) en ne regardant que les pixels hors de `mask` (rectangles
/// physiques), dans les zones modifiées `zones`.
///
/// Quelques vignettes texturées, hors du masque et bien réparties, sont cherchées dans
/// `ib` à au plus `radius` pixels physiques. Le décalage n'est retenu que si au moins
/// `MIN_AGREE` vignettes s'accordent (à un pixel près) et qu'elles sont la majorité de
/// celles retrouvées : un changement de contenu sur place, une vidéo ou du bruit ne donnent
/// pas de décalage cohérent. Un décalage nul n'est pas un défilement : `None`.
pub fn estimate_shift(
    (a, ia): (&Gray, &RgbaImage),
    (b, ib): (&Gray, &RgbaImage),
    mask: &[Rect],
    zones: &[Rect],
    radius: i32,
) -> Option<Shift> {
    let f = a.f as i32;
    // Côté pair en pixels réduits : exact une fois réduit de moitié.
    let ps = (PATCH_PX / f).max(8) & !1;
    if !a.same_geometry(b)
        || a.src != b.src
        || ia.dimensions() != a.src
        || ib.dimensions() != b.src
        || (a.w as i32) < 2 * ps
        || (a.h as i32) < 2 * ps
    {
        return None;
    }
    let table = MaskTable::new(a, mask);
    // Vignettes candidates : grille alignée sur le côté des vignettes (coordonnées paires, exactes une
    // fois réduites de moitié), une marge d'un pixel hors du masque.
    let mut cands: Vec<(f32, i32, i32)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for z in zones {
        let gr = a.to_gray_rect(z);
        let mut y = (gr.y + ps - 1) / ps * ps;
        while y + ps <= gr.bottom() {
            let mut x = (gr.x + ps - 1) / ps * ps;
            while x + ps <= gr.right() {
                if table.free(x - 1, y - 1, ps + 2) && seen.insert((x, y)) {
                    let relief = texture(a, x, y, ps);
                    if relief >= MIN_TEXTURE {
                        cands.push((relief, x, y));
                    }
                }
                x += ps;
            }
            y += ps;
        }
    }
    cands.sort_by(|p, q| q.0.total_cmp(&p.0));
    // Les plus texturées d'abord, espacées : des votes indépendants.
    let mut chosen: Vec<(i32, i32)> = Vec::new();
    for &(_, x, y) in &cands {
        if chosen
            .iter()
            .all(|c| (c.0 - x).abs().max((c.1 - y).abs()) >= 2 * ps)
        {
            chosen.push((x, y));
            if chosen.len() == MAX_PATCHES {
                break;
            }
        }
    }
    if chosen.len() < MIN_AGREE {
        return None;
    }
    let frames = Frames {
        a,
        b,
        ha: half(a),
        hb: half(b),
        ib,
        table,
        ps,
    };
    let r = (radius / f).max(4);
    let mut votes: Vec<((i32, i32), Rect)> = Vec::new();
    for &(x, y) in &chosen {
        let p = Patch::new(ia, Rect::new(x * f, y * f, ps * f, ps * f));
        // Un décalage déjà trouvé est essayé d'abord : un seul parcours complet suffit
        // quand tout défile ensemble.
        let known = votes
            .iter()
            .map(|v| v.0)
            .find(|&(dx, dy)| frames.matches(&p, dx, dy));
        if let Some(d) = known.or_else(|| frames.search(&p, x, y, r)) {
            votes.push((d, p.rect));
        }
    }
    // Le décalage qui rassemble le plus de votes à un pixel près (puis le plus de votes exacts).
    let near = |u: (i32, i32), v: (i32, i32)| (u.0 - v.0).abs().max((u.1 - v.1).abs());
    let (_, _, best) = votes
        .iter()
        .map(|v| {
            let close = votes.iter().filter(|w| near(w.0, v.0) <= 1).count();
            let exact = votes.iter().filter(|w| w.0 == v.0).count();
            (close, exact, v.0)
        })
        .max_by_key(|&(c, e, _)| (c, e))?;
    let agree: Vec<Rect> = votes
        .iter()
        .filter(|v| near(v.0, best) <= 1)
        .map(|v| v.1)
        .collect();
    if agree.len() < MIN_AGREE || agree.len() * 2 <= votes.len() || near(best, (0, 0)) <= 1 {
        return None;
    }
    Some(Shift {
        dx: best.0,
        dy: best.1,
        patches: agree,
    })
}

/// Comportement du pourtour d'un bloc face à un décalage global.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RingMotion {
    /// Le pourtour a suivi le décalage.
    Moved,
    /// Le pourtour n'a pas bougé (barre d'outils, panneau voisin qui ne défile pas).
    Static,
    /// Impossible à dire : pourtour uni, ou presque entièrement masqué.
    Unknown,
}

/// Vérifie, bloc par bloc, que ce qui entoure un bloc a bien suivi un décalage global :
/// seuls les pixels hors du masque, dans les deux images, sont comparés.
pub struct RingCheck<'a> {
    ia: &'a RgbaImage,
    ib: &'a RgbaImage,
    table: MaskTable,
    f: i32,
}

impl<'a> RingCheck<'a> {
    /// `a` : version réduite de `ia`, pour la géométrie du masque.
    pub fn new(a: &Gray, ia: &'a RgbaImage, ib: &'a RgbaImage, mask: &[Rect]) -> RingCheck<'a> {
        RingCheck {
            ia,
            ib,
            table: MaskTable::new(a, mask),
            f: a.f as i32,
        }
    }

    fn free(&self, x: i32, y: i32) -> bool {
        self.table
            .free(x.div_euclid(self.f), y.div_euclid(self.f), 1)
    }

    /// Compare le pourtour de `block` (bande de `margin` pixels) sans décalage et avec
    /// (dx, dy), un pixel sur deux dans chaque direction.
    pub fn motion(&self, block: &Rect, margin: i32, (dx, dy): (i32, i32)) -> RingMotion {
        if self.ia.dimensions() != self.ib.dimensions() {
            return RingMotion::Unknown;
        }
        let (w, h) = (self.ia.width() as i32, self.ia.height() as i32);
        let ring = block.expand(margin, margin);
        let (ra, rb) = (self.ia.as_raw(), self.ib.as_raw());
        let at = |x: i32, y: i32| (y as usize * w as usize + x as usize) * 4;
        let inside = |x: i32, y: i32| x >= 0 && y >= 0 && x < w && y < h;
        let (mut n, mut sum, mut moved, mut still) = (0u32, 0u64, 0u64, 0u64);
        let mut samples = Vec::new();
        for y in (ring.y..ring.bottom()).step_by(2) {
            for x in (ring.x..ring.right()).step_by(2) {
                let (sx, sy) = (x + dx, y + dy);
                if block.contains_point(x, y)
                    || !inside(x, y)
                    || !inside(sx, sy)
                    || !self.free(x, y)
                    || !self.free(sx, sy)
                {
                    continue;
                }
                let v = luma_at(ra, at(x, y));
                samples.push(v);
                sum += v as u64;
                moved += v.abs_diff(luma_at(rb, at(sx, sy))) as u64;
                still += v.abs_diff(luma_at(rb, at(x, y))) as u64;
                n += 1;
            }
        }
        if n < 64 {
            return RingMotion::Unknown;
        }
        let mean = sum as f32 / n as f32;
        let energy = samples
            .iter()
            .map(|v| (*v as f32 - mean).abs())
            .sum::<f32>()
            / n as f32;
        if energy < 6.0 {
            return RingMotion::Unknown;
        }
        let (moved, still) = (moved as f32 / n as f32, still as f32 / n as f32);
        let gap = (energy * 0.2).max(4.0);
        if moved + gap < still {
            RingMotion::Moved
        } else if still + gap < moved {
            RingMotion::Static
        } else {
            RingMotion::Unknown
        }
    }
}

/// Décale le contenu de `img` de (dx, dy) à l'intérieur de `zone` (le reste de l'image ne
/// bouge pas). Rend les bandes découvertes, dont le contenu est inconnu.
pub fn shift_within(img: &mut RgbaImage, zone: Rect, dx: i32, dy: i32) -> Vec<Rect> {
    let (w, h) = img.dimensions();
    let z = zone.clamp_to(w, h);
    if z.w <= 0 || z.h <= 0 || (dx == 0 && dy == 0) {
        return Vec::new();
    }
    if dx.abs() >= z.w || dy.abs() >= z.h {
        return vec![z];
    }
    let src =
        image::imageops::crop_imm(img, z.x as u32, z.y as u32, z.w as u32, z.h as u32).to_image();
    let stride = w as usize * 4;
    let sstride = z.w as usize * 4;
    let (x0, x1) = (dx.max(0), (z.w + dx).min(z.w));
    let raw: &mut [u8] = img;
    for y in 0..z.h {
        let sy = y - dy;
        if sy < 0 || sy >= z.h {
            continue;
        }
        let d = (z.y + y) as usize * stride + (z.x + x0) as usize * 4;
        let s = sy as usize * sstride + (x0 - dx) as usize * 4;
        let len = (x1 - x0) as usize * 4;
        raw[d..d + len].copy_from_slice(&src.as_raw()[s..s + len]);
    }
    let mut unknown = Vec::new();
    if dy > 0 {
        unknown.push(Rect::new(z.x, z.y, z.w, dy));
    } else if dy < 0 {
        unknown.push(Rect::new(z.x, z.bottom() + dy, z.w, -dy));
    }
    if dx > 0 {
        unknown.push(Rect::new(z.x, z.y, dx, z.h));
    } else if dx < 0 {
        unknown.push(Rect::new(z.right() + dx, z.y, -dx, z.h));
    }
    unknown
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

    /// Vérifie que les bandes pavent `r` sans trou et qu'aucune ne coupe un texte.
    fn check_bands(bands: &[Rect], r: &Rect, texts: &[Rect]) {
        assert_eq!(bands[0].y, r.y, "{bands:?}");
        assert_eq!(bands.last().unwrap().bottom(), r.bottom(), "{bands:?}");
        for w in bands.windows(2) {
            assert!(w[1].y <= w[0].bottom(), "trou entre bandes : {bands:?}");
            assert!(w[1].y > w[0].y, "{bands:?}");
        }
        for b in bands {
            assert_eq!((b.x, b.w), (r.x, r.w));
            assert!(b.h >= MIN_BAND / 2, "bande trop basse : {b:?}");
            for t in texts {
                let inside = t.y >= b.y && t.bottom() <= b.bottom();
                assert!(inside || !b.intersects(t), "{b:?} coupe le texte {t:?}");
            }
        }
        for t in texts {
            assert!(bands.iter().any(|b| t.y >= b.y && t.bottom() <= b.bottom()));
        }
    }

    /// Écran 1920x1080 : barre latérale bordée d'un trait, lignes de texte de hauteurs et
    /// d'espacements variés dans les deux colonnes.
    fn screen() -> (RgbaImage, Vec<Rect>) {
        let mut img = blank(1920, 1080);
        for y in 0..1080 {
            for x in 0..300 {
                img.put_pixel(x, y, Rgba([200, 205, 215, 255]));
            }
            img.put_pixel(300, y, Rgba([120, 120, 130, 255]));
        }
        let mut texts = Vec::new();
        for i in 0..6 {
            texts.push(Rect::new(24, 70 + i * 47, 200, 17));
        }
        let mut y = 50;
        for i in 0..20 {
            let h = if i % 4 == 0 { 30 } else { 20 };
            texts.push(Rect::new(360, y, 900 + (i % 3) * 150, h));
            y += h + if i % 3 == 2 { 40 } else { 13 };
        }
        for (i, t) in texts.iter().enumerate() {
            draw_text(&mut img, *t, i as u32 + 1);
        }
        (img, texts)
    }

    #[test]
    fn bands_follow_gutters_between_lines() {
        let (img, texts) = screen();
        let g = Gray::from_rgba(&img, factor_for(1920));
        let r = Rect::new(0, 0, 1920, 1080);
        for n in [2, 3, 4, 8] {
            let bands = split_bands(&g, &r, n);
            assert!(bands.len() >= 2 && bands.len() <= n, "n={n} : {bands:?}");
            check_bands(&bands, &r, &texts);
        }
        // Zone décalée, coordonnées non alignées sur le facteur de réduction.
        let r = Rect::new(311, 33, 1301, 777);
        let bands = split_bands(&g, &r, 4);
        assert!(bands.len() >= 2, "{bands:?}");
        let inner: Vec<Rect> = texts
            .iter()
            .filter(|t| t.y >= r.y && t.bottom() <= r.bottom())
            .copied()
            .collect();
        check_bands(&bands, &r, &inner);
    }

    #[test]
    fn bands_have_comparable_heights() {
        let (img, _) = screen();
        let g = Gray::from_rgba(&img, 2);
        let bands = split_bands(&g, &Rect::new(0, 0, 1920, 1080), 4);
        assert_eq!(bands.len(), 4, "{bands:?}");
        for b in &bands {
            assert!((140..=410).contains(&b.h), "{bands:?}");
        }
    }

    #[test]
    fn no_band_without_gutter() {
        // Texture partout (photo, vidéo) : aucune rangée unie, on ne coupe pas.
        let img = RgbaImage::from_fn(1280, 720, |x, y| {
            let v = ((x * 7) ^ (y * 13)) as u8;
            Rgba([v, v, v, 255])
        });
        let r = Rect::new(0, 0, 1280, 720);
        assert_eq!(split_bands(&Gray::from_rgba(&img, 2), &r, 4), vec![r]);
        // Zone trop basse pour deux bandes, ou un seul thread.
        let (img, _) = screen();
        let g = Gray::from_rgba(&img, 2);
        let low = Rect::new(0, 40, 1920, 2 * MIN_BAND - 1);
        assert_eq!(split_bands(&g, &low, 4), vec![low]);
        let full = Rect::new(0, 0, 1920, 1080);
        assert_eq!(split_bands(&g, &full, 1), vec![full]);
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
    /// Page de texte décalée de (dx, dy), avec des « traductions » de l'overlay dessinées
    /// par-dessus à des places fixes (mode hide : elles ne défilent pas avec la page).
    fn scrolled_page(dx: i32, dy: i32, seed: u32, overlay: &[Rect]) -> RgbaImage {
        // Page plus grande que l'écran, dont on montre une fenêtre décalée.
        let mut page = blank(1600, 1400);
        for i in 0..38 {
            let r = Rect::new(220 + (i % 3) * 20, 20 + i * 34, 700 - (i % 4) * 90, 22);
            draw_text(&mut page, r, seed + i as u32);
            let side = Rect::new(1060, 30 + i * 35, 260, 18);
            draw_text(&mut page, side, seed + 100 + i as u32);
        }
        let mut img =
            image::imageops::crop_imm(&page, (160 - dx) as u32, (300 - dy) as u32, 1280, 720)
                .to_image();
        for (k, o) in overlay.iter().enumerate() {
            for y in o.y..o.bottom() {
                for x in o.x..o.right() {
                    img.put_pixel(x as u32, y as u32, Rgba([30, 30, 40, 255]));
                }
            }
            draw_text(&mut img, o.expand(-6, -4), 500 + k as u32);
        }
        img
    }

    fn overlay_rects() -> Vec<Rect> {
        vec![
            Rect::new(70, 120, 520, 40),
            Rect::new(70, 300, 600, 40),
            Rect::new(880, 400, 300, 30),
        ]
    }

    fn whole(img: &RgbaImage) -> Vec<Rect> {
        vec![Rect::new(0, 0, img.width() as i32, img.height() as i32)]
    }

    #[test]
    fn shift_follows_scroll_outside_mask() {
        let ov = overlay_rects();
        let a = scrolled_page(0, 0, 1, &ov);
        let ga = Gray::from_rgba(&a, 2);
        // Défilement impair (non multiple du facteur de réduction), vers le bas, plus grand.
        for dy in [-87, 64, -150, 3] {
            let b = scrolled_page(0, dy, 1, &ov);
            let gb = Gray::from_rgba(&b, 2);
            let s = estimate_shift((&ga, &a), (&gb, &b), &ov, &whole(&a), 240)
                .unwrap_or_else(|| panic!("défilement de {dy} non trouvé"));
            assert_eq!((s.dx, s.dy), (0, dy));
            assert!(s.patches.len() >= MIN_AGREE);
            assert!(
                s.patches
                    .iter()
                    .all(|p| !ov.iter().any(|o| o.intersects(p)))
            );
        }
    }

    #[test]
    fn shift_follows_window_move() {
        let ov = overlay_rects();
        let a = scrolled_page(0, 0, 2, &ov);
        let b = scrolled_page(-41, 26, 2, &ov);
        let (ga, gb) = (Gray::from_rgba(&a, 2), Gray::from_rgba(&b, 2));
        let s = estimate_shift((&ga, &a), (&gb, &b), &ov, &whole(&a), 240)
            .expect("déplacement non trouvé");
        assert_eq!((s.dx, s.dy), (-41, 26));
        // Écran sans réduction (f = 1).
        let (ga, gb) = (Gray::from_rgba(&a, 1), Gray::from_rgba(&b, 1));
        let s = estimate_shift((&ga, &a), (&gb, &b), &ov, &whole(&a), 240)
            .expect("déplacement non trouvé (f = 1)");
        assert_eq!((s.dx, s.dy), (-41, 26));
    }

    #[test]
    fn no_shift_without_consistent_motion() {
        let ov = overlay_rects();
        let a = scrolled_page(0, 0, 3, &ov);
        let ga = Gray::from_rgba(&a, 2);
        let all = whole(&a);
        // Contenu remplacé sur place (autre page) : aucun décalage cohérent.
        let b = scrolled_page(0, 0, 77, &ov);
        let gb = Gray::from_rgba(&b, 2);
        assert!(estimate_shift((&ga, &a), (&gb, &b), &ov, &all, 240).is_none());
        // Image identique : pas de défilement.
        assert!(estimate_shift((&ga, &a), (&ga, &a), &ov, &all, 240).is_none());
        // Bruit partout (vidéo) : les vignettes ne se retrouvent nulle part.
        let noise = |seed: u32| {
            let mut s = seed;
            RgbaImage::from_fn(1280, 720, |_, _| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                let v = (s >> 24) as u8;
                Rgba([v, v, v, 255])
            })
        };
        let (na, nb) = (noise(5), noise(9));
        let (gna, gnb) = (Gray::from_rgba(&na, 2), Gray::from_rgba(&nb, 2));
        assert!(estimate_shift((&gna, &na), (&gnb, &nb), &[], &all, 240).is_none());
        // Tout est sous le masque : rien à comparer.
        let b = scrolled_page(0, -60, 3, &ov);
        let gb = Gray::from_rgba(&b, 2);
        assert!(estimate_shift((&ga, &a), (&gb, &b), &all, &all, 240).is_none());
        // Seules les zones modifiées sont regardées : aucune, aucun décalage.
        assert!(estimate_shift((&ga, &a), (&gb, &b), &ov, &[], 240).is_none());
        // Défilement au-delà du rayon de recherche : pas de fausse correspondance.
        let b = scrolled_page(0, -200, 3, &ov);
        let gb = Gray::from_rgba(&b, 2);
        assert!(estimate_shift((&ga, &a), (&gb, &b), &ov, &all, 120).is_none());
    }

    #[test]
    fn ring_check_tells_moving_from_static_blocks() {
        let ov = overlay_rects();
        let a = scrolled_page(0, 0, 6, &ov);
        let b = scrolled_page(0, -60, 6, &ov);
        let ga = Gray::from_rgba(&a, 2);
        // Bloc au milieu du texte qui défile.
        let block = Rect::new(300, 500, 200, 22);
        let check = RingCheck::new(&ga, &a, &b, &ov);
        assert_eq!(check.motion(&block, 24, (0, -60)), RingMotion::Moved);
        // Même image : le pourtour n'a pas suivi le décalage.
        let check = RingCheck::new(&ga, &a, &a, &ov);
        assert_eq!(check.motion(&block, 24, (0, -60)), RingMotion::Static);
        // Pourtour uni : impossible à dire.
        let plain = blank(1280, 720);
        let gp = Gray::from_rgba(&plain, 2);
        let check = RingCheck::new(&gp, &plain, &plain, &[]);
        assert_eq!(check.motion(&block, 24, (0, -60)), RingMotion::Unknown);
        // Pourtour entièrement masqué : impossible à dire.
        let check = RingCheck::new(&ga, &a, &b, &[block.expand(40, 40)]);
        assert_eq!(check.motion(&block, 24, (0, -60)), RingMotion::Unknown);
    }

    #[test]
    fn shifted_reference_differs_only_where_revealed() {
        let a = scrolled_page(0, 0, 4, &[]);
        let b = scrolled_page(0, -90, 4, &[]);
        // Seule la colonne de gauche défile ; la droite (barre latérale) reste en place.
        let zone = Rect::new(0, 0, 860, 720);
        let mut b = b;
        for y in 0..720 {
            for x in 860..1280 {
                b.put_pixel(x, y, *a.get_pixel(x, y));
            }
        }
        let mut reference = a.clone();
        let unknown = shift_within(&mut reference, zone, 0, -90);
        assert_eq!(unknown, vec![Rect::new(0, 630, 860, 90)]);
        let mut gr = Gray::from_rgba(&reference, 2);
        for r in &unknown {
            gr.mark_unknown(r);
        }
        let regions = DiffGrid::compute(&gr, &Gray::from_rgba(&b, 2), &[])
            .unwrap()
            .regions();
        assert!(!regions.is_empty());
        for r in &regions {
            assert!(
                r.y >= 600 && r.right() <= 900,
                "zone relue inattendue : {r:?}"
            );
        }
        // Bande découverte unie dans la nouvelle image : relue quand même (damier).
        let plain = blank(1280, 720);
        let regions = DiffGrid::compute(&gr, &Gray::from_rgba(&plain, 2), &[])
            .unwrap()
            .regions();
        assert!(regions.iter().any(|r| r.y <= 640 && r.bottom() >= 710));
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
            // Mode direct, écran immobile : image comparée octet par octet à la précédente.
            let same = a.clone();
            let t3 = std::time::Instant::now();
            let mut eq = false;
            for _ in 0..n {
                eq = std::hint::black_box(&a) == std::hint::black_box(&same);
            }
            let t_same = t3.elapsed() / n;
            assert!(eq);
            // Mode hide, défilement : estimation du décalage, pire cas (aucun accord, chaque
            // vignette cherchée en entier) et cas courant (tout défile ensemble).
            let all = [Rect::new(0, 0, w as i32, h as i32)];
            let noise = |seed: u32| {
                let mut s = seed;
                RgbaImage::from_fn(w, h, |_, _| {
                    s ^= s << 13;
                    s ^= s >> 17;
                    s ^= s << 5;
                    let v = (s >> 24) as u8;
                    Rgba([v, v, v, 255])
                })
            };
            let (na, nb) = (noise(3), noise(4));
            let (gna, gnb) = (Gray::from_rgba(&na, f), Gray::from_rgba(&nb, f));
            let t4 = std::time::Instant::now();
            assert!(estimate_shift((&gna, &na), (&gnb, &nb), &[], &all, 240).is_none());
            let t_shift_worst = t4.elapsed();
            // Texture à grain de quelques pixels (texte, icônes), décalée de 37 px.
            let page = RgbaImage::from_fn(w, h, |x, y| {
                let v = ((x / 5).wrapping_mul(2654435761) ^ (y / 3).wrapping_mul(40503)) >> 7;
                let v = (v ^ (v >> 9)) as u8;
                Rgba([v, v, v, 255])
            });
            let sb = image::imageops::crop_imm(&page, 0, 37, w, h - 37).to_image();
            let sa = image::imageops::crop_imm(&page, 0, 0, w, h - 37).to_image();
            let (gsa, gsb) = (Gray::from_rgba(&sa, f), Gray::from_rgba(&sb, f));
            let t5 = std::time::Instant::now();
            let shift = estimate_shift((&gsb, &sb), (&gsa, &sa), &[], &all, 240);
            let t_shift = t5.elapsed();
            assert_eq!(shift.map(|s| (s.dx, s.dy)), Some((0, 37)));
            eprintln!(
                "{w}x{h} f={f} : gris {t_gray:?}, diff {t_diff:?} ({} zone), suivi pire cas 20 blocs {t_track:?}, image identique {t_same:?}, décalage {t_shift:?} (pire cas {t_shift_worst:?})",
                regions.len()
            );
        }
    }
}
