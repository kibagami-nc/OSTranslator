//! Détection de la langue du texte lu, pour `source_lang = "auto"` : l'OCR passe au
//! modèle Tesseract de la langue détectée (accents et lettres propres à la langue).
//!
//! Détection par mots outils (« le », « und », « the »...) : fiable sur quelques
//! phrases, même lues sans accents par le modèle anglais. Les écritures non latines
//! sont reconnues par leurs caractères.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Mots outils les plus fréquents, en minuscules, aussi sans accents (le modèle
/// anglais de Tesseract les perd).
const STOPWORDS: &[(&str, &[&str])] = &[
    (
        "en",
        &[
            "the", "and", "of", "to", "is", "you", "your", "are", "this", "that", "with", "for",
            "not", "have", "was", "will", "be", "it", "on", "in", "an", "or", "from", "can", "all",
            "has", "what", "do", "my", "we",
        ],
    ),
    (
        "fr",
        &[
            "de", "en", "le", "la", "les", "des", "du", "et", "est", "un", "une", "vous", "pas",
            "pour", "que", "qui", "dans", "sur", "avec", "ce", "cette", "sont", "votre", "nous",
            "je", "au", "aux", "ne", "il", "elle", "ou", "mais", "été", "ete", "être", "etre",
        ],
    ),
    (
        "de",
        &[
            "der", "die", "das", "und", "ist", "nicht", "ein", "eine", "zu", "den", "mit", "sie",
            "ich", "auf", "für", "fur", "von", "dem", "des", "wird", "sind", "auch", "es", "wir",
            "noch", "oder", "kann", "werden",
        ],
    ),
    (
        "es",
        &[
            "de", "en", "el", "los", "las", "que", "y", "es", "una", "por", "con", "para", "del",
            "su", "lo", "como", "pero", "más", "mas", "está", "esta", "tu", "se", "al", "sus",
            "muy", "también", "tambien", "hay",
        ],
    ),
    (
        "it",
        &[
            "il", "di", "che", "è", "per", "non", "una", "sono", "della", "gli", "con", "del",
            "le", "si", "lo", "nel", "alla", "anche", "questo", "come", "ma", "più", "piu", "hai",
            "ho", "tuo",
        ],
    ),
    (
        "pt",
        &[
            "de", "em", "o", "os", "que", "e", "do", "da", "dos", "das", "não", "nao", "uma", "um",
            "para", "com", "por", "você", "voce", "seu", "sua", "mais", "está", "foi", "ao", "no",
            "na", "são", "sao",
        ],
    ),
    (
        "nl",
        &[
            "de", "het", "een", "en", "van", "is", "niet", "dat", "op", "te", "zijn", "met",
            "voor", "je", "ik", "wordt", "maar", "ook", "naar", "kan", "uw", "deze",
        ],
    ),
];

/// Langue d'un texte d'après son écriture, pour les écritures non latines.
fn script_language(text: &str) -> Option<&'static str> {
    let (mut kana, mut han, mut hangul, mut cyr, mut arabic, mut thai, mut letters) =
        (0, 0, 0, 0, 0, 0, 0);
    for c in text.chars() {
        if !c.is_alphabetic() {
            continue;
        }
        letters += 1;
        match c as u32 {
            0x3040..=0x30FF => kana += 1,
            0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF => han += 1,
            0xAC00..=0xD7AF | 0x1100..=0x11FF => hangul += 1,
            0x0400..=0x04FF => cyr += 1,
            0x0600..=0x06FF => arabic += 1,
            0x0E00..=0x0E7F => thai += 1,
            _ => {}
        }
    }
    if letters == 0 {
        return None;
    }
    let share = |n: i32| n * 2 > letters;
    if kana > 0 && share(kana + han) {
        Some("ja")
    } else if share(han) {
        Some("zh")
    } else if share(hangul) {
        Some("ko")
    } else if share(cyr) {
        // Lettres propres à l'ukrainien.
        if text.chars().any(|c| matches!(c, 'і' | 'ї' | 'є' | 'ґ')) {
            Some("uk")
        } else {
            Some("ru")
        }
    } else if share(arabic) {
        Some("ar")
    } else if share(thai) {
        Some("th")
    } else {
        None
    }
}

/// Points par langue pour un texte : mots outils reconnus (ou écriture).
pub fn score(text: &str) -> HashMap<&'static str, f32> {
    let mut out: HashMap<&'static str, f32> = HashMap::new();
    if let Some(lang) = script_language(text) {
        // Une écriture se reconnaît sans ambiguïté dès quelques caractères.
        let n = text.chars().filter(|c| c.is_alphabetic()).count() as f32;
        let s = if n >= 4.0 { MIN_EVIDENCE + n / 2.0 } else { n };
        out.insert(lang, s);
        return out;
    }
    for word in text.split(|c: char| !c.is_alphabetic()) {
        if word.is_empty() {
            continue;
        }
        let w = word.to_lowercase();
        // Un mot partagé par plusieurs langues (« de », « en ») compte pour une part.
        let langs: Vec<&'static str> = STOPWORDS
            .iter()
            .filter(|(_, words)| words.contains(&w.as_str()))
            .map(|(lang, _)| *lang)
            .collect();
        for lang in &langs {
            *out.entry(lang).or_default() += 1.0 / langs.len() as f32;
        }
    }
    out
}

/// Vrai si `text` est sans doute possible dans la langue `iso` (ex. déjà dans la
/// langue cible : inutile de le traduire). Prudent : faux dans le doute.
pub fn is_language(text: &str, iso: &str) -> bool {
    let iso = iso
        .split(['-', '_'])
        .next()
        .unwrap_or(iso)
        .to_ascii_lowercase();
    let scores = score(text);
    let mine = scores.get(iso.as_str()).copied().unwrap_or(0.0);
    let others = scores
        .iter()
        .filter(|(l, _)| **l != iso)
        .map(|(_, s)| *s)
        .fold(0.0, f32::max);
    (mine >= 2.0 && others == 0.0) || (mine >= 3.0 && mine >= others * 2.0)
}

/// Suit la langue des textes lus au fil des captures.
#[derive(Debug, Default)]
pub struct Detector {
    scores: HashMap<&'static str, f32>,
    current: Option<&'static str>,
    last_decay: Option<Instant>,
}

/// Points minimum avant d'annoncer une langue.
const MIN_EVIDENCE: f32 = 3.0;
/// La langue en tête doit dépasser la deuxième d'autant pour qu'on change.
const SWITCH_RATIO: f32 = 1.5;
/// Oubli progressif, par tranche de temps (et non par appel : une capture lue en
/// plusieurs bandes compte comme une seule) : une nouvelle langue finit par l'emporter.
const DECAY: f32 = 0.9;
const DECAY_PERIOD: Duration = Duration::from_millis(500);

impl Detector {
    /// Ajoute les textes d'une capture. Renvoie la langue courante.
    pub fn observe<'a>(
        &mut self,
        texts: impl IntoIterator<Item = &'a str>,
    ) -> Option<&'static str> {
        self.observe_at(texts, Instant::now())
    }

    fn observe_at<'a>(
        &mut self,
        texts: impl IntoIterator<Item = &'a str>,
        now: Instant,
    ) -> Option<&'static str> {
        let mut fresh: HashMap<&'static str, f32> = HashMap::new();
        for t in texts {
            for (l, s) in score(t) {
                *fresh.entry(l).or_default() += s;
            }
        }
        if fresh.is_empty() {
            return self.current;
        }
        let periods = self.last_decay.map_or(0.0, |t| {
            now.saturating_duration_since(t).as_secs_f32() / DECAY_PERIOD.as_secs_f32()
        });
        if periods >= 1.0 || self.last_decay.is_none() {
            let factor = DECAY.powf(periods.min(100.0));
            for v in self.scores.values_mut() {
                *v *= factor;
            }
            self.last_decay = Some(now);
        }
        for (l, s) in fresh {
            *self.scores.entry(l).or_default() += s;
        }
        let mut ranked: Vec<(&'static str, f32)> =
            self.scores.iter().map(|(l, s)| (*l, *s)).collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(b.0)));
        let (best, best_score) = ranked[0];
        let second = ranked.get(1).map_or(0.0, |r| r.1);
        if best_score >= MIN_EVIDENCE
            && Some(best) != self.current
            && best_score >= second * SWITCH_RATIO
        {
            self.current = Some(best);
        }
        self.current
    }

    #[cfg(test)]
    pub fn current(&self) -> Option<&'static str> {
        self.current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detect(texts: &[&str]) -> Option<&'static str> {
        let mut d = Detector::default();
        d.observe(texts.iter().copied())
    }

    #[test]
    fn detects_latin_languages_from_a_few_sentences() {
        assert_eq!(
            detect(&[
                "Your inventory is full, drop an item first.",
                "Press any key to continue."
            ]),
            Some("en")
        );
        assert_eq!(
            detect(&[
                "Les parametres ont ete enregistres avec succes.",
                "Voulez-vous vraiment quitter la partie ?",
                "Le vieux chateau est dans la nuit."
            ]),
            Some("fr")
        );
        assert_eq!(
            detect(&[
                "Die Einstellungen wurden gespeichert und sind jetzt aktiv.",
                "Das ist nicht der Weg, den ich mit dir gehen will."
            ]),
            Some("de")
        );
        assert_eq!(
            detect(&[
                "El juego se ha guardado y los cambios son para todos.",
                "Hay que volver por el camino del norte con la llave."
            ]),
            Some("es")
        );
    }

    #[test]
    fn recognizes_text_already_in_target_language() {
        assert!(is_language(
            "Voulez-vous vraiment quitter la partie ?",
            "fr"
        ));
        assert!(is_language(
            "Les paramètres ont été enregistrés avec succès.",
            "fr-FR"
        ));
        assert!(!is_language(
            "Your inventory is full, drop an item first.",
            "fr"
        ));
        assert!(is_language(
            "Your inventory is full, drop an item first and try again.",
            "en"
        ));
        // Trop court pour trancher : on traduit.
        assert!(!is_language("Paramètres", "fr"));
        assert!(!is_language("New Game", "en"));
        assert!(is_language("设置已保存，请重新启动游戏", "zh"));
    }

    #[test]
    fn de_and_en_do_not_make_french_or_spanish_dutch() {
        // Seulement « de » : partagé par plusieurs langues, on ne tranche pas (et
        // surtout pas pour le néerlandais).
        assert_ne!(
            detect(&[
                "Paramètres de son",
                "Options de jeu",
                "Mode de difficulté",
                "Langue de l'interface"
            ]),
            Some("nl")
        );
        assert_eq!(
            detect(&[
                "Niveau de difficulté de la partie en cours",
                "Le jeu reprend dans un instant"
            ]),
            Some("fr")
        );
        assert_eq!(
            detect(&[
                "Guardar partida en el menú de opciones",
                "Volver al juego con los amigos"
            ]),
            Some("es")
        );
        assert_eq!(
            detect(&["Het spel is opgeslagen en de instellingen zijn niet gewijzigd."]),
            Some("nl")
        );
    }

    #[test]
    fn many_bands_of_one_capture_decay_once() {
        let mut d = Detector::default();
        let t0 = Instant::now();
        d.observe_at(["Le jeu est en pause, voulez-vous quitter la partie ?"], t0);
        // Huit bandes lues au même instant, sans mot outil : rien n'est oublié.
        for _ in 0..8 {
            d.observe_at(["Options"], t0);
        }
        d.observe_at(["The game is paused."], t0);
        assert_eq!(d.current, Some("fr"));
    }

    #[test]
    fn needs_enough_evidence() {
        assert_eq!(detect(&["Settings"]), None);
        assert_eq!(detect(&["OK"]), None);
    }

    #[test]
    fn detects_scripts() {
        assert_eq!(detect(&["设置已保存，请重新启动游戏"]), Some("zh"));
        assert_eq!(
            detect(&["設定を保存しました。ゲームを再起動してください"]),
            Some("ja")
        );
        assert_eq!(
            detect(&["설정이 저장되었습니다 게임을 다시 시작하세요"]),
            Some("ko")
        );
        assert_eq!(
            detect(&["Настройки сохранены, перезапустите игру"]),
            Some("ru")
        );
    }

    #[test]
    fn switches_when_the_screen_changes_language() {
        let mut d = Detector::default();
        let en = [
            "The game has been saved and you can quit now.",
            "Do you want to load your last save?",
        ];
        let fr = [
            "La partie est sauvegardée et vous pouvez quitter.",
            "Voulez-vous charger la dernière sauvegarde ?",
            "Les options sont dans le menu du jeu.",
        ];
        let t0 = Instant::now();
        assert_eq!(d.observe_at(en, t0), Some("en"));
        // Une capture française isolée ne suffit pas toujours, mais quelques-unes oui.
        for i in 1..=4 {
            d.observe_at(fr, t0 + DECAY_PERIOD * i);
        }
        assert_eq!(d.current(), Some("fr"));
    }
}
