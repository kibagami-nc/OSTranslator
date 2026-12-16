use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use image::{
    ExtendedColorType, GrayImage, ImageEncoder, RgbaImage,
    codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder},
    imageops,
};

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::config::OcrConfig;
use crate::langdetect::Detector;
use crate::preprocess::{self, PAD, auto_scale, prepare};
use crate::textfix;
use crate::translate::tesseract_lang;

/// Hauteur de ligne supposée tant qu'aucun texte n'a été lu.
const INITIAL_LINE_HEIGHT: f32 = 18.0;
/// Part de `min_confidence` en dessous de laquelle un mot n'est jamais repêché.
const RESCUE_FACTOR: f32 = 0.35;
/// Blocs dont plus de cette part des caractères sont des symboles parasites : ignorés.
const MAX_GARBAGE_RATIO: f32 = 0.3;

#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    pub text: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub block: i32,
    pub par: i32,
    pub line: i32,
    /// Confiance Tesseract (0-100).
    pub conf: f32,
}

/// Paragraphe de texte détecté, en pixels de l'image capturée.
#[derive(Debug, Clone, PartialEq)]
pub struct TextBlock {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub lines: usize,
    /// Hauteur moyenne d'une ligne (sert à choisir la taille de police).
    pub line_height: f32,
}

/// Langue de l'OCR choisie d'après le texte lu (`source_lang = "auto"`).
#[derive(Default)]
struct AutoLanguage {
    detector: Detector,
    /// Modèles Tesseract installés (rempli par `check`).
    installed: Vec<String>,
    /// Langues demandées à Tesseract pour la prochaine lecture.
    active: String,
    /// Langues détectées mais non installées, déjà signalées.
    warned: Vec<String>,
}

pub struct Tesseract {
    path: PathBuf,
    /// Dossier `tessdata` fourni avec l'application (installeur Windows, AppImage).
    tessdata: Option<PathBuf>,
    languages: String,
    auto: Option<Mutex<AutoLanguage>>,
    psm: u8,
    min_conf: f32,
    /// 0 = automatique (selon la hauteur des lignes déjà lues).
    upscale: f32,
    /// Hauteur de ligne observée (pixels de la capture), en bits de f32.
    learned_line_height: AtomicU32,
}

impl Tesseract {
    pub fn new(cfg: &OcrConfig, languages: String) -> Self {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        let (path, tessdata) = locate_tesseract(&cfg.tesseract_path, exe_dir.as_deref());
        tracing::debug!(?path, ?tessdata, "Tesseract");
        let auto = (languages == "auto").then(|| {
            Mutex::new(AutoLanguage {
                active: "eng".into(),
                ..Default::default()
            })
        });
        Self {
            path,
            tessdata,
            languages,
            auto,
            psm: cfg.psm,
            min_conf: cfg.min_confidence,
            upscale: if cfg.upscale <= 0.0 {
                0.0
            } else {
                cfg.upscale.clamp(1.0, 4.0)
            },
            learned_line_height: AtomicU32::new(INITIAL_LINE_HEIGHT.to_bits()),
        }
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.path);
        // Un seul thread OpenMP : on lance un processus par capture, inutile de saturer le CPU.
        cmd.env("OMP_THREAD_LIMIT", "1");
        if let Some(dir) = &self.tessdata {
            cmd.env("TESSDATA_PREFIX", dir);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd
    }

    /// Vérifie que Tesseract est installé et que les langues demandées sont disponibles.
    pub fn check(&self) -> Result<()> {
        let out = self
            .command()
            .arg("--list-langs")
            .output()
            .with_context(|| {
                format!(
                    "Tesseract introuvable (`{}`). Installe-le ou renseigne ocr.tesseract_path.",
                    self.path.display()
                )
            })?;
        let listing = String::from_utf8_lossy(&out.stdout);
        let installed: Vec<&str> = listing.lines().skip(1).map(str::trim).collect();
        if let Some(auto) = &self.auto {
            auto.lock().unwrap_or_else(|e| e.into_inner()).installed =
                installed.iter().map(|s| s.to_string()).collect();
        }
        let wanted = if self.auto.is_some() {
            "eng"
        } else {
            &self.languages
        };
        let missing: Vec<&str> = wanted
            .split('+')
            .filter(|l| !installed.contains(l))
            .collect();
        if !missing.is_empty() {
            bail!(
                "langue(s) Tesseract manquante(s) : {} (installées : {})",
                missing.join(", "),
                installed.join(", ")
            );
        }
        Ok(())
    }

    /// Facteur d'agrandissement pour une image `w`×`h`.
    fn scale_for(&self, w: u32, h: u32) -> f32 {
        if self.upscale > 0.0 {
            return self.upscale;
        }
        let lh = f32::from_bits(self.learned_line_height.load(Ordering::Relaxed));
        auto_scale(lh, w, h)
    }

    /// Mémorise la hauteur de ligne lue (moyenne glissante), pour régler l'agrandissement
    /// des prochaines images : la taille du texte d'une application change peu.
    fn learn(&self, blocks: &[TextBlock]) {
        let mut heights: Vec<f32> = blocks
            .iter()
            .filter(|b| b.line_height > 4.0)
            .map(|b| b.line_height)
            .collect();
        if heights.is_empty() {
            return;
        }
        heights.sort_by(f32::total_cmp);
        let median = heights[heights.len() / 2];
        let old = f32::from_bits(self.learned_line_height.load(Ordering::Relaxed));
        let new = old * 0.5 + median * 0.5;
        self.learned_line_height
            .store(new.to_bits(), Ordering::Relaxed);
    }

    pub fn recognize(&self, img: &RgbaImage) -> Result<Vec<TextBlock>> {
        let (blocks, used) = self.recognize_once(img)?;
        // Langue détectée à l'instant (ici ou par un autre thread pendant la lecture) :
        // relecture avec le bon modèle (accents...).
        if self.detect_language(&blocks, &used) {
            return Ok(self.recognize_once(img)?.0);
        }
        Ok(blocks)
    }

    /// Une lecture ; renvoie aussi les langues Tesseract utilisées.
    fn recognize_once(&self, img: &RgbaImage) -> Result<(Vec<TextBlock>, String)> {
        let (w, h) = img.dimensions();
        let scale = self.scale_for(w, h);
        let gray = imageops::grayscale(img);
        let languages = match &self.auto {
            Some(a) => a.lock().unwrap_or_else(|e| e.into_inner()).active.clone(),
            None => self.languages.clone(),
        };
        let mut scored = self.run(&prepare(&gray, scale), scale, &languages)?;
        // Sous-titres cerclés de noir, texte clair sur une photo : Tesseract voit le
        // contour ou le décor plutôt que les lettres.
        // Seconde lecture sur le seul texte clair ; elle remplace la première là où
        // elle est plus sûre d'elle.
        if preprocess::bright_text_likely(&gray) {
            let extra = self.run(&preprocess::bright_text(&gray, scale), scale, &languages)?;
            scored = merge_passes(scored, extra);
        }
        let blocks: Vec<TextBlock> = scored.into_iter().map(|(b, _)| b).collect();
        self.learn(&blocks);
        Ok((blocks, languages))
    }

    /// Lance Tesseract sur une image préparée (agrandie de `scale`, marge `PAD`) et
    /// ramène les blocs en pixels de l'image d'origine.
    /// En mode automatique, passe au modèle Tesseract de la langue détectée.
    /// Vrai s'il faut relire : le modèle actif n'est plus celui de la lecture `used`.
    fn detect_language(&self, blocks: &[TextBlock], used: &str) -> bool {
        let Some(auto) = &self.auto else { return false };
        let mut a = auto.lock().unwrap_or_else(|e| e.into_inner());
        let Some(iso) = a.detector.observe(blocks.iter().map(|b| b.text.as_str())) else {
            return a.active != used;
        };
        let model = tesseract_lang(iso);
        let wanted = match model {
            "eng" => "eng".to_string(),
            // Les modèles latins lisent aussi l'anglais ; les autres écritures non.
            "fra" | "deu" | "spa" | "ita" | "por" | "nld" | "pol" | "tur" | "vie" | "ind" => {
                model.to_string()
            }
            other => format!("{other}+eng"),
        };
        // Un modèle d'écriture non latine (« jpn+eng ») lit aussi l'anglais, alors que le
        // modèle anglais ne verrait plus jamais les kana ou les idéogrammes : on ne
        // l'abandonne pas sur la foi de quelques mots anglais à l'écran.
        let script_model = a.active.ends_with("+eng");
        if wanted == a.active || (script_model && !wanted.contains('+')) {
            return a.active != used;
        }
        if a.installed.is_empty() || a.installed.iter().any(|l| l == model) {
            tracing::info!("langue détectée : {iso}, OCR avec le modèle {wanted}");
            a.active = wanted;
            return true;
        } else if !a.warned.iter().any(|l| l == model) {
            tracing::warn!(
                "langue détectée : {iso}, mais le modèle Tesseract `{model}` n'est pas installé \
                 (paquet tesseract-ocr-{model} sous Linux)"
            );
            a.warned.push(model.to_string());
        }
        a.active != used
    }

    fn run(
        &self,
        prepared: &GrayImage,
        scale: f32,
        languages: &str,
    ) -> Result<Vec<(TextBlock, f32)>> {
        let png = encode_gray_png(prepared)?;
        let mut child = self
            .command()
            .args(["stdin", "stdout", "-l", languages, "--psm"])
            .arg(self.psm.to_string())
            .arg("tsv")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("lancement de Tesseract impossible")?;

        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("stdin Tesseract indisponible"))?;
        // Écriture dans un thread pour ne pas bloquer si Tesseract écrit avant d'avoir tout lu.
        let writer = std::thread::spawn(move || stdin.write_all(&png));
        let out = child.wait_with_output().context("attente de Tesseract")?;
        let _ = writer.join();

        if !out.status.success() {
            bail!("Tesseract a échoué ({})", out.status);
        }
        let tsv = String::from_utf8_lossy(&out.stdout);
        let mut blocks = group_scored(parse_tsv(&tsv, self.min_conf));
        let k = 1.0 / scale;
        let pad = (PAD as f32 * scale).round();
        for (b, _) in &mut blocks {
            // Bords ramenés en pixels d'origine puis bornés à l'image : un cadre qui
            // déborde dans la marge rétrécit au lieu de glisser.
            let (x0, y0) = (((b.x - pad) * k).max(0.0), ((b.y - pad) * k).max(0.0));
            let (x1, y1) = ((b.x + b.w - pad) * k, (b.y + b.h - pad) * k);
            b.x = x0;
            b.y = y0;
            b.w = (x1 - x0).max(1.0);
            b.h = (y1 - y0).max(1.0);
            b.line_height *= k;
        }
        Ok(blocks)
    }
}

/// Fusionne deux lectures : un bloc de `extra` remplace les blocs de `first` qu'il
/// chevauche s'il est plus fiable (confiance pondérée par la longueur du texte).
fn merge_passes(
    first: Vec<(TextBlock, f32)>,
    extra: Vec<(TextBlock, f32)>,
) -> Vec<(TextBlock, f32)> {
    let score = |(b, c): &(TextBlock, f32)| {
        c * b.text.chars().filter(|c| c.is_alphanumeric()).count() as f32
    };
    let mut out = first;
    for e in extra {
        let rivals: f32 = out.iter().filter(|o| overlaps(&o.0, &e.0)).map(score).sum();
        if score(&e) > rivals {
            out.retain(|o| !overlaps(&o.0, &e.0));
            out.push(e);
        }
    }
    out
}

fn overlaps(a: &TextBlock, b: &TextBlock) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

fn encode_gray_png(gray: &GrayImage) -> Result<Vec<u8>> {
    let mut buf = Cursor::new(Vec::with_capacity(gray.len() / 4));
    PngEncoder::new_with_quality(&mut buf, CompressionType::Fast, PngFilter::Sub).write_image(
        gray.as_raw(),
        gray.width(),
        gray.height(),
        ExtendedColorType::L8,
    )?;
    Ok(buf.into_inner())
}

/// Parse la sortie `tsv` de Tesseract et garde les mots (niveau 5) assez fiables.
pub fn parse_tsv(tsv: &str, min_conf: f32) -> Vec<Word> {
    // Seuil de repêchage : un mot peu sûr mais entouré de mots sûrs est gardé.
    let floor = min_conf * RESCUE_FACTOR;
    let words: Vec<Word> = tsv
        .lines()
        .skip(1)
        .filter_map(|line| {
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() < 12 || f[0] != "5" {
                return None;
            }
            let text = f[11].trim();
            let conf: f32 = f[10].parse().ok()?;
            if text.is_empty() || conf < floor || textfix::is_garbage_word(text, conf) {
                return None;
            }
            Some(Word {
                text: text.to_string(),
                block: f[2].parse().ok()?,
                par: f[3].parse().ok()?,
                line: f[4].parse().ok()?,
                x: f[6].parse().ok()?,
                y: f[7].parse().ok()?,
                w: f[8].parse().ok()?,
                h: f[9].parse().ok()?,
                conf,
            })
        })
        .collect();
    rescue(words, min_conf)
}

/// Les mots sous `min_conf` ne sont gardés que s'ils ressemblent à un mot (lettres) et
/// que leur ligne contient un mot sûr : une phrase à trous se traduit plus mal qu'un
/// mot mal orthographié, mais un bloc entier peu sûr est du bruit (icône, image).
fn rescue(words: Vec<Word>, min_conf: f32) -> Vec<Word> {
    let key = |w: &Word| (w.block, w.par, w.line);
    let confident: std::collections::HashSet<(i32, i32, i32)> = words
        .iter()
        .filter(|w| w.conf >= min_conf)
        .map(key)
        .collect();
    words
        .into_iter()
        .filter(|w| {
            if w.conf >= min_conf {
                return true;
            }
            let letters = w.text.chars().filter(|c| c.is_alphabetic()).count();
            let total = w.text.chars().count();
            confident.contains(&key(w)) && letters >= 2 && letters * 5 >= total * 4
        })
        .collect()
}

/// Écritures sans espace entre les mots (chinois, japonais). Le coréen en met.
fn is_unspaced(c: char) -> bool {
    is_cjk(c) && !matches!(c as u32, 0xAC00..=0xD7AF)
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF)
}

/// Regroupe les mots en paragraphes (même bloc + même paragraphe Tesseract).
#[cfg(test)]
pub fn group_blocks(words: Vec<Word>) -> Vec<TextBlock> {
    group_scored(words).into_iter().map(|(b, _)| b).collect()
}

/// Comme [`group_blocks`], avec la confiance moyenne des mots de chaque bloc.
fn group_scored(words: Vec<Word>) -> Vec<(TextBlock, f32)> {
    let mut blocks: Vec<(TextBlock, f32)> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let (b, p) = (words[i].block, words[i].par);
        let mut j = i;
        while j < words.len() && words[j].block == b && words[j].par == p {
            j += 1;
        }
        let par = &words[i..j];
        i = j;
        for group in split_spaced_lines(par) {
            if let Some(b) = make_block(group) {
                blocks.push(b);
            }
        }
    }
    blocks
}

/// Coupe un paragraphe Tesseract là où deux lignes sont nettement espacées : des lignes
/// séparées d'un vide plus grand qu'une demi-ligne sont des textes distincts (messages,
/// boutons). Sans ça, le regroupement varie d'une relecture à l'autre.
fn split_spaced_lines(par: &[Word]) -> Vec<&[Word]> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut k = 0;
    // (y0, y1) de la ligne précédente
    let mut prev: Option<(i32, i32)> = None;
    while k < par.len() {
        let line = par[k].line;
        let mut e = k;
        let (mut y0, mut y1) = (i32::MAX, i32::MIN);
        while e < par.len() && par[e].line == line {
            y0 = y0.min(par[e].y);
            y1 = y1.max(par[e].y + par[e].h);
            e += 1;
        }
        if let Some((py0, py1)) = prev {
            let lh = ((py1 - py0) + (y1 - y0)) / 2;
            if y0 - py1 > lh / 2 {
                out.push(&par[start..k]);
                start = k;
            }
        }
        prev = Some((y0, y1));
        k = e;
    }
    if start < par.len() {
        out.push(&par[start..]);
    }
    out
}

fn make_block(group: &[Word]) -> Option<(TextBlock, f32)> {
    let mut line_texts: Vec<String> = Vec::new();
    let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    let mut line_heights: Vec<i32> = Vec::new();
    let mut cur_line = i32::MIN;
    let (mut ly0, mut ly1) = (0, 0);
    let mut prev_char: Option<char> = None;

    for w in group {
        x0 = x0.min(w.x);
        y0 = y0.min(w.y);
        x1 = x1.max(w.x + w.w);
        y1 = y1.max(w.y + w.h);
        if w.line != cur_line {
            if cur_line != i32::MIN {
                line_heights.push(ly1 - ly0);
            }
            cur_line = w.line;
            line_texts.push(String::new());
            prev_char = None;
            ly0 = w.y;
            ly1 = w.y + w.h;
        } else {
            ly0 = ly0.min(w.y);
            ly1 = ly1.max(w.y + w.h);
        }
        let text = line_texts.last_mut()?;
        // Pas d'espace entre deux caractères CJK adjacents.
        let first = w.text.chars().next();
        let glue =
            matches!((prev_char, first), (Some(a), Some(b)) if is_unspaced(a) && is_unspaced(b));
        if !text.is_empty() && !glue {
            text.push(' ');
        }
        text.push_str(&w.text);
        prev_char = w.text.chars().last();
    }
    line_heights.push(ly1 - ly0);

    // Lignes recollées en une phrase (mots coupés en fin de ligne), puis erreurs
    // d'OCR courantes corrigées : le moteur de traduction reçoit un texte propre.
    let text = textfix::clean(&textfix::join_lines(&line_texts));
    let avg_lh = line_heights.iter().sum::<i32>() as f32 / line_heights.len().max(1) as f32;
    let conf = group.iter().map(|w| w.conf).sum::<f32>() / group.len().max(1) as f32;
    (is_translatable(&text) && textfix::garbage_ratio(&text) <= MAX_GARBAGE_RATIO).then(|| {
        (
            TextBlock {
                text,
                x: x0 as f32,
                y: y0 as f32,
                w: (x1 - x0) as f32,
                h: (y1 - y0) as f32,
                lines: line_texts.len(),
                line_height: avg_lh,
            },
            conf,
        )
    })
}

/// Ignore les blocs sans vrai texte (chiffres, symboles, bruit d'OCR).
/// Vrai texte, pas du bruit d'OCR (icônes, bordures lues comme `. re)` ou `fe GB 28 om`),
/// ni un nombre ou un compteur (`59s`, `1m 0s`).
pub fn is_translatable(text: &str) -> bool {
    let cjk = text.chars().filter(|c| is_cjk(*c)).count();
    if cjk >= 2 {
        return true;
    }
    let visible: Vec<char> = text.chars().filter(|c| !c.is_whitespace()).collect();
    let letters = visible.iter().filter(|c| c.is_alphabetic()).count();
    if letters < 2 || letters * 2 < visible.len() {
        return false;
    }
    let tokens: Vec<&str> = text.split_whitespace().collect();
    // Au moins un mot de 3 lettres ou plus...
    let has_word = tokens
        .iter()
        .any(|t| t.chars().filter(|c| c.is_alphabetic()).count() >= 3);
    // ...ou un seul mot court entièrement alphabétique (« OK », « Go »).
    let lone_short = tokens.len() == 1 && tokens[0].chars().all(char::is_alphabetic);
    has_word || lone_short
}

const TESSERACT_EXE: &str = if cfg!(windows) {
    "tesseract.exe"
} else {
    "tesseract"
};

/// Trouve l'exécutable Tesseract et, s'il est fourni avec l'application, son dossier `tessdata`.
///
/// Un chemin explicite dans la config est utilisé tel quel. Avec la valeur par défaut
/// (`tesseract`), on cherche dans l'ordre :
/// 1. une copie à côté de l'exécutable (`tesseract/` pour l'installeur Windows et l'archive
///    portable, ou dans le même dossier pour l'AppImage) ;
/// 2. sous Windows, l'installation UB Mannheim dans Program Files ;
/// 3. sinon `tesseract` via le `PATH`.
fn locate_tesseract(configured: &str, exe_dir: Option<&Path>) -> (PathBuf, Option<PathBuf>) {
    if configured != "tesseract" {
        return (PathBuf::from(configured), None);
    }
    if let Some(dir) = exe_dir {
        let bundled = [dir.join("tesseract"), dir.to_path_buf()];
        for base in bundled {
            let exe = base.join(TESSERACT_EXE);
            if !exe.is_file() {
                continue;
            }
            let tessdata = [
                base.join("tessdata"),
                dir.join("../share/ostranslator/tessdata"),
            ]
            .into_iter()
            .find(|d| d.is_dir());
            return (exe, tessdata);
        }
    }
    #[cfg(windows)]
    for var in ["ProgramFiles", "LOCALAPPDATA"] {
        if let Some(root) = std::env::var_os(var) {
            let mut exe = PathBuf::from(root);
            if var == "LOCALAPPDATA" {
                exe.push("Programs");
            }
            exe.push("Tesseract-OCR");
            exe.push(TESSERACT_EXE);
            if exe.is_file() {
                return (exe, None);
            }
        }
    }
    (PathBuf::from(configured), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TSV: &str = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
1\t1\t0\t0\t0\t0\t0\t0\t800\t600\t-1\t\n\
2\t1\t1\t0\t0\t0\t10\t10\t300\t60\t-1\t\n\
5\t1\t1\t1\t1\t1\t10\t10\t80\t20\t96.5\tHello\n\
5\t1\t1\t1\t1\t2\t100\t12\t90\t18\t95.1\tworld\n\
5\t1\t1\t1\t2\t1\t10\t40\t120\t20\t91.0\tsecond\n\
5\t1\t1\t1\t2\t2\t140\t40\t40\t20\t12.0\tjunk\n\
5\t1\t2\t1\t1\t1\t400\t300\t50\t20\t90.0\t42\n\
5\t1\t3\t1\t1\t1\t10\t500\t70\t20\t88.0\tBonjour\n";

    #[test]
    fn parses_words_and_filters_low_confidence() {
        let words = parse_tsv(TSV, 45.0);
        let texts: Vec<_> = words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, ["Hello", "world", "second", "42", "Bonjour"]);
    }

    #[test]
    fn low_confidence_words_are_rescued_only_next_to_confident_ones() {
        let tsv = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
5\t1\t1\t1\t1\t1\t10\t10\t80\t20\t96\tLe\n\
5\t1\t1\t1\t1\t2\t100\t10\t80\t20\t30\tchâteau\n\
5\t1\t1\t1\t1\t3\t190\t10\t30\t20\t30\t#4%\n\
5\t1\t2\t1\t1\t1\t10\t300\t80\t20\t30\tseul\n";
        let texts: Vec<_> = parse_tsv(tsv, 45.0).into_iter().map(|w| w.text).collect();
        assert_eq!(texts, ["Le", "château"]);
    }

    #[test]
    fn groups_paragraph_and_drops_numbers() {
        let blocks = group_blocks(parse_tsv(TSV, 45.0));
        assert_eq!(blocks.len(), 2, "le bloc « 42 » doit être ignoré");
        let b = &blocks[0];
        assert_eq!(b.text, "Hello world second");
        assert_eq!(b.lines, 2);
        assert_eq!((b.x, b.y), (10.0, 10.0));
        assert_eq!((b.w, b.h), (180.0, 50.0));
        assert!(b.line_height > 15.0 && b.line_height < 25.0);
        assert_eq!(blocks[1].text, "Bonjour");
    }

    #[test]
    fn cjk_words_are_not_space_separated() {
        let words = vec![
            Word {
                text: "你好".into(),
                x: 0,
                y: 0,
                w: 40,
                h: 20,
                block: 1,
                par: 1,
                line: 1,
                conf: 90.0,
            },
            Word {
                text: "世界".into(),
                x: 40,
                y: 0,
                w: 40,
                h: 20,
                block: 1,
                par: 1,
                line: 1,
                conf: 90.0,
            },
        ];
        let blocks = group_blocks(words);
        assert_eq!(blocks[0].text, "你好世界");
    }

    #[test]
    fn translatable_filter() {
        assert!(is_translatable("OK"));
        assert!(is_translatable("设置"));
        assert!(!is_translatable("1234"));
        assert!(!is_translatable("--- |"));
        assert!(!is_translatable("a"));
        assert!(!is_translatable("fe GB 28 om"));
        assert!(!is_translatable(". re)"));
        assert!(!is_translatable("1m 0s"));
        assert!(!is_translatable("59s"));
        assert!(is_translatable("Connection lost, retrying soon."));
        assert!(is_translatable("Level 12"));
    }

    fn word(text: &str, x: i32, y: i32, line: i32) -> Word {
        Word {
            text: text.into(),
            x,
            y,
            w: 60,
            h: 40,
            block: 1,
            par: 1,
            line,
            conf: 90.0,
        }
    }

    #[test]
    fn spaced_lines_of_one_paragraph_are_split() {
        // Deux lignes collées (même paragraphe), puis une ligne loin en dessous.
        let words = vec![
            word("Settings", 100, 190, 1),
            word("saved.", 170, 190, 1),
            word("Really", 100, 235, 2),
            word("saved.", 170, 235, 2),
            word("Connection", 100, 400, 3),
            word("lost.", 170, 400, 3),
        ];
        let blocks = group_blocks(words);
        assert_eq!(blocks.len(), 2, "{blocks:?}");
        assert_eq!(blocks[0].text, "Settings saved. Really saved.");
        assert_eq!(blocks[0].lines, 2);
        assert_eq!(blocks[1].text, "Connection lost.");
    }

    #[test]
    fn finds_bundled_tesseract_and_tessdata() {
        let root = std::env::temp_dir().join(format!("ost-tess-{}", std::process::id()));
        let app = root.join("app");
        std::fs::create_dir_all(app.join("tesseract/tessdata")).unwrap();
        std::fs::write(app.join("tesseract").join(TESSERACT_EXE), b"").unwrap();

        let (exe, data) = locate_tesseract("tesseract", Some(&app));
        assert_eq!(exe, app.join("tesseract").join(TESSERACT_EXE));
        assert_eq!(data, Some(app.join("tesseract/tessdata")));

        // Chemin explicite : utilisé tel quel, sans tessdata imposé.
        let (exe, data) = locate_tesseract("/opt/tess", Some(&app));
        assert_eq!(exe, PathBuf::from("/opt/tess"));
        assert_eq!(data, None);

        // Disposition AppImage : usr/bin/tesseract + usr/share/ostranslator/tessdata.
        let bin = root.join("usr/bin");
        std::fs::create_dir_all(root.join("usr/share/ostranslator/tessdata")).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join(TESSERACT_EXE), b"").unwrap();
        let (exe, data) = locate_tesseract("tesseract", Some(&bin));
        assert_eq!(exe, bin.join(TESSERACT_EXE));
        assert!(data.unwrap().ends_with("share/ostranslator/tessdata"));

        let _ = std::fs::remove_dir_all(&root);
    }
}

/// Banc d'essai de l'OCR sur les images de `tests/ocr` (générées par
/// `scripts/gen_ocr_fixtures.py`). Nécessite Tesseract avec `eng` et `fra` :
/// `cargo test --release ocr_benchmark -- --ignored --nocapture`.
#[cfg(test)]
mod bench {
    use super::*;
    use std::path::Path;

    fn levenshtein(a: &[char], b: &[char]) -> usize {
        let mut prev: Vec<usize> = (0..=b.len()).collect();
        for (i, ca) in a.iter().enumerate() {
            let mut cur = vec![i + 1; b.len() + 1];
            for (j, cb) in b.iter().enumerate() {
                cur[j + 1] = (prev[j] + usize::from(ca != cb))
                    .min(prev[j + 1] + 1)
                    .min(cur[j] + 1);
            }
            prev = cur;
        }
        prev[b.len()]
    }

    /// Taux d'erreur par caractère (0 = parfait, 1 = rien de juste).
    fn cer(got: &str, expected: &str) -> f32 {
        let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        let (g, e): (Vec<char>, Vec<char>) = (
            norm(got).chars().collect(),
            norm(expected).chars().collect(),
        );
        (levenshtein(&g, &e) as f32 / e.len().max(1) as f32).min(1.0)
    }

    /// Recadre au plus près du texte, comme les zones modifiées du mode direct.
    fn tight_crop(img: &RgbaImage) -> RgbaImage {
        let gray = imageops::grayscale(img);
        let bg = preprocess::border_background(&gray) as i32;
        let (w, h) = gray.dimensions();
        let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
        for (x, y, p) in gray.enumerate_pixels() {
            if (p.0[0] as i32 - bg).abs() > 60 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
        if x1 <= x0 || y1 <= y0 {
            return img.clone();
        }
        imageops::crop_imm(img, x0, y0, x1 - x0, y1 - y0).to_image()
    }

    fn read_text(ocr: &Tesseract, img: &RgbaImage) -> String {
        let mut blocks = ocr.recognize(img).unwrap();
        blocks.sort_by(|a, b| (a.y, a.x).partial_cmp(&(b.y, b.x)).unwrap());
        blocks
            .iter()
            .map(|b| b.text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    #[ignore]
    fn ocr_benchmark() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ocr");
        let mut paths: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "png"))
            .collect();
        paths.sort();
        let upscale: f32 = std::env::var("OSTR_BENCH_UPSCALE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.0);
        let (mut total_full, mut total_crop) = (0.0, 0.0);
        for p in &paths {
            let expected = std::fs::read_to_string(p.with_extension("txt")).unwrap();
            let name = p.file_stem().unwrap().to_string_lossy().to_string();
            let lang = if name.contains("_fr") { "fra" } else { "eng" };
            let cfg = OcrConfig {
                upscale,
                ..OcrConfig::default()
            };
            let img = image::open(p).unwrap().to_rgba8();
            // Instance neuve par image : la hauteur de ligne apprise ne fuit pas.
            let full = cer(
                &read_text(&Tesseract::new(&cfg, lang.into()), &img),
                &expected,
            );
            let crop = cer(
                &read_text(&Tesseract::new(&cfg, lang.into()), &tight_crop(&img)),
                &expected,
            );
            println!("{name:<24} pleine={full:.3} recadrée={crop:.3}");
            if std::env::var("OSTR_BENCH_SHOW").is_ok() {
                println!("  {}", read_text(&Tesseract::new(&cfg, lang.into()), &img));
            }
            total_full += full;
            total_crop += crop;
        }
        let n = paths.len().max(1) as f32;
        println!(
            "CER moyen : pleine={:.4} recadrée={:.4}",
            total_full / n,
            total_crop / n
        );
    }
}
