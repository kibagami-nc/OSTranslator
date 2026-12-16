use std::io::{Cursor, Write};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use image::{
    ExtendedColorType, ImageEncoder, RgbaImage,
    codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder},
    imageops,
};

use crate::config::OcrConfig;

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

pub struct Tesseract {
    path: String,
    languages: String,
    psm: u8,
    min_conf: f32,
    upscale: f32,
}

impl Tesseract {
    pub fn new(cfg: &OcrConfig, languages: String) -> Self {
        Self {
            path: cfg.tesseract_path.clone(),
            languages,
            psm: cfg.psm,
            min_conf: cfg.min_confidence,
            upscale: cfg.upscale.clamp(1.0, 4.0),
        }
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.path);
        // Un seul thread OpenMP : on lance un processus par capture, inutile de saturer le CPU.
        cmd.env("OMP_THREAD_LIMIT", "1");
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
                    self.path
                )
            })?;
        let listing = String::from_utf8_lossy(&out.stdout);
        let installed: Vec<&str> = listing.lines().skip(1).map(str::trim).collect();
        let missing: Vec<&str> = self
            .languages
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

    pub fn recognize(&self, img: &RgbaImage) -> Result<Vec<TextBlock>> {
        let scaled;
        let src = if self.upscale > 1.01 {
            let (w, h) = img.dimensions();
            scaled = imageops::resize(
                img,
                (w as f32 * self.upscale) as u32,
                (h as f32 * self.upscale) as u32,
                imageops::FilterType::Triangle,
            );
            &scaled
        } else {
            img
        };
        let png = encode_gray_png(src)?;
        let mut child = self
            .command()
            .args(["stdin", "stdout", "-l", &self.languages, "--psm"])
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
        let mut blocks = group_blocks(parse_tsv(&tsv, self.min_conf));
        if self.upscale > 1.01 {
            let k = 1.0 / self.upscale;
            for b in &mut blocks {
                b.x *= k;
                b.y *= k;
                b.w *= k;
                b.h *= k;
                b.line_height *= k;
            }
        }
        Ok(blocks)
    }
}

fn encode_gray_png(img: &RgbaImage) -> Result<Vec<u8>> {
    let gray = imageops::grayscale(img);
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
    tsv.lines()
        .skip(1)
        .filter_map(|line| {
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() < 12 || f[0] != "5" {
                return None;
            }
            let text = f[11].trim();
            let conf: f32 = f[10].parse().ok()?;
            if text.is_empty() || conf < min_conf {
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
            })
        })
        .collect()
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF)
}

/// Regroupe les mots en paragraphes (même bloc + même paragraphe Tesseract).
pub fn group_blocks(words: Vec<Word>) -> Vec<TextBlock> {
    let mut blocks: Vec<TextBlock> = Vec::new();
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

fn make_block(group: &[Word]) -> Option<TextBlock> {
    {
        let mut text = String::new();
        let mut lines = 0usize;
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
                lines += 1;
                ly0 = w.y;
                ly1 = w.y + w.h;
            } else {
                ly0 = ly0.min(w.y);
                ly1 = ly1.max(w.y + w.h);
            }
            // Pas d'espace entre deux caractères CJK adjacents.
            let first = w.text.chars().next();
            let glue = matches!((prev_char, first), (Some(a), Some(b)) if is_cjk(a) && is_cjk(b));
            if !text.is_empty() && !glue {
                text.push(' ');
            }
            text.push_str(&w.text);
            prev_char = w.text.chars().last();
        }
        line_heights.push(ly1 - ly0);

        let avg_lh = line_heights.iter().sum::<i32>() as f32 / line_heights.len().max(1) as f32;
        is_translatable(&text).then(|| TextBlock {
            text,
            x: x0 as f32,
            y: y0 as f32,
            w: (x1 - x0) as f32,
            h: (y1 - y0) as f32,
            lines,
            line_height: avg_lh,
        })
    }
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
}
