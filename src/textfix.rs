//! Nettoyage du texte reconnu par Tesseract avant traduction.
//!
//! Toutes les fonctions sont pures et volontairement prudentes : un texte
//! correct ne doit jamais être abîmé. Le texte CJK passe tel quel.

/// Mots qui suivent typiquement le pronom anglais « I » : permet de
/// corriger un « | » isolé sans toucher aux séparateurs de menus.
const I_FOLLOWERS: &[&str] = &[
    "am", "was", "have", "had", "will", "would", "can", "can't", "cannot", "could", "couldn't",
    "do", "don't", "did", "didn't", "should", "shall", "must", "may", "might", "need", "want",
    "think", "know", "see", "saw", "love", "like", "hate", "guess", "mean", "just", "also",
    "really", "never", "always", "feel", "hope", "said", "got", "won't", "wasn't", "haven't",
];

/// Mots courts (≤ 2 lettres) réels en anglais, français, allemand, espagnol.
const SHORT_WORDS: &[&str] = &[
    // anglais
    "a", "i", "an", "am", "as", "at", "be", "by", "do", "go", "he", "hi", "if", "in", "is", "it",
    "me", "my", "no", "of", "oh", "ok", "on", "or", "so", "to", "up", "us", "we",
    // français
    "à", "y", "ô", "de", "du", "en", "et", "il", "je", "la", "le", "ma", "ne", "ni", "ou", "où",
    "sa", "se", "si", "ta", "te", "tu", "un", "va", "vu", "ça", "eu", "là", "au", "ce", "on", "ai",
    "as", "es", "es", "ah", "eh", "id", // allemand
    "ab", "da", "er", "es", "ja", "im", "ob", "um", "zu", "wo", // espagnol
    "o", "e", "u", "al", "el", "ha", "lo", "mi", "sí", "su", "ti", "tú", "ya", "yo",
];

/// Caractères parasites typiques (bords de fenêtres, soulignements…).
const JUNK_CHARS: &[char] = &[
    '|', '¦', '_', '~', '`', '^', '\\', '®', '‘', '’', '‚', '‛', '\'', '¬', '¤', '¨', '¯', '´',
    '¸', '•', '·',
];

/// Ligatures typographiques mal gérées par les moteurs de traduction.
const LIGATURES: &[(char, &str)] = &[
    ('\u{FB00}', "ff"),
    ('\u{FB01}', "fi"),
    ('\u{FB02}', "fl"),
    ('\u{FB03}', "ffi"),
    ('\u{FB04}', "ffl"),
    ('\u{FB05}', "st"),
    ('\u{FB06}', "st"),
];

/// Idéogrammes, kana, ponctuation CJK et formes pleine chasse. Le hangûl
/// n'en fait pas partie : le coréen sépare ses mots par des espaces.
fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3000..=0x303F
        | 0x3040..=0x30FF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xF900..=0xFAFF
        | 0xFF00..=0xFFEF
        | 0x20000..=0x2FFFF)
}

/// Lettre de l'alphabet latin (accents et latin étendu compris).
fn is_latin_letter(c: char) -> bool {
    c.is_alphabetic() && (c as u32) < 0x0250
}

/// Ponctuation « normale » qu'on s'attend à trouver dans du texte d'écran.
fn is_common_punct(c: char) -> bool {
    is_cjk(c)
        || matches!(
            c,
            '.' | ','
                | ';'
                | ':'
                | '!'
                | '?'
                | '\''
                | '"'
                | '’'
                | '‘'
                | '“'
                | '”'
                | '«'
                | '»'
                | '„'
                | '‹'
                | '›'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '-'
                | '–'
                | '—'
                | '‐'
                | '…'
                | '/'
                | '&'
                | '%'
                | '+'
                | '='
                | '*'
                | '#'
                | '@'
                | '$'
                | '€'
                | '£'
                | '¥'
                | '¿'
                | '¡'
                | '°'
                | '<'
                | '>'
        )
}

/// Vrai si le jeton ne contient ni lettre, ni chiffre, ni caractère CJK.
fn is_symbol_only(tok: &str) -> bool {
    !tok.chars().any(|c| c.is_alphanumeric() || is_cjk(c))
}

/// Jeton purement parasite (ex. « | », « _ », « ~ », « ’ »).
fn is_junk_token(tok: &str) -> bool {
    !tok.is_empty() && tok.chars().all(|c| JUNK_CHARS.contains(&c))
}

/// Jeton de ponctuation acceptable en début de paragraphe.
fn start_punct_ok(tok: &str) -> bool {
    let mut it = tok.chars();
    match (it.next(), it.next()) {
        (Some(c), None) => matches!(
            c,
            '«' | '“'
                | '„'
                | '"'
                | '('
                | '['
                | '{'
                | '¿'
                | '¡'
                | '-'
                | '–'
                | '#'
                | '$'
                | '€'
                | '£'
                | '…'
                | '*'
                | '+'
        ),
        _ => tok.chars().all(|c| {
            matches!(
                c,
                '«' | '“' | '„' | '"' | '(' | '[' | '{' | '¿' | '¡' | '.' | '…' | '-'
            )
        }),
    }
}

/// Jeton de ponctuation acceptable en fin de paragraphe (typographie
/// française : « Bonjour ! » doit garder son point d'exclamation).
fn end_punct_ok(tok: &str) -> bool {
    let mut it = tok.chars();
    match (it.next(), it.next()) {
        (Some(c), None) => matches!(
            c,
            '!' | '?'
                | '.'
                | '…'
                | ':'
                | ';'
                | ','
                | '»'
                | '”'
                | '"'
                | ')'
                | ']'
                | '}'
                | '%'
                | '€'
                | '$'
                | '£'
                | '¥'
                | '*'
                | '+'
        ),
        _ => tok.chars().all(|c| {
            matches!(
                c,
                '.' | '!' | '?' | '…' | '»' | '”' | '"' | ')' | ']' | '}' | '%'
            )
        }),
    }
}

/// Début de ligne qui suit un vrai trait d'union (« Voulez-vous », « Est-ce »,
/// « well-known » coupés en fin de ligne) : ce n'est pas une coupure de mot.
const HYPHEN_SUFFIXES: &[&str] = &[
    "vous", "nous", "je", "tu", "il", "ils", "elle", "elles", "on", "ce", "ci", "là", "le", "la",
    "les", "moi", "toi", "lui", "leur", "leurs", "y", "en", "t", "même", "mêmes",
];
const HYPHEN_PREFIXES: &[&str] = &[
    "well", "self", "non", "co", "ex", "anti", "multi", "pre", "post", "all", "half", "high",
    "low", "long", "short", "first", "second", "third", "one", "two", "three", "four", "five",
    "sous", "demi", "semi", "mini", "auto", "contre", "après", "avant", "arrière", "grand", "peut",
    "est", "c'est", "qu'est",
];

fn keeps_hyphen(before: &str, line: &str) -> bool {
    let prev = before
        .rsplit(char::is_whitespace)
        .next()
        .unwrap_or("")
        .to_lowercase();
    let next: String = line
        .split(|c: char| !c.is_alphabetic())
        .next()
        .unwrap_or("")
        .to_lowercase();
    HYPHEN_SUFFIXES.contains(&next.as_str()) || HYPHEN_PREFIXES.contains(&prev.as_str())
}

/// Assemble les lignes d'un paragraphe en une seule phrase.
///
/// - « transla- » + « tion » → « translation » ;
/// - le trait d'union est conservé si la ligne suivante commence par une
///   majuscule ou un chiffre (« Jean- » + « Pierre » → « Jean-Pierre »), ou s'il
///   relie un mot composé connu (« Voulez- » + « vous ») ;
/// - pas d'espace entre deux caractères CJK ;
/// - une seule espace sinon.
pub fn join_lines(lines: &[String]) -> String {
    let mut out = String::new();
    for raw in lines {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if out.is_empty() {
            out.push_str(line);
            continue;
        }
        let first = line.chars().next().unwrap_or(' ');
        if let Some((stem_len, soft)) = hyphen_stem(&out) {
            if soft || (first.is_lowercase() && !keeps_hyphen(&out[..stem_len], line)) {
                // Coupure de mot : on recolle sans le trait d'union.
                out.truncate(stem_len);
                out.push_str(line);
                continue;
            }
            if first.is_uppercase() || first.is_numeric() || first.is_lowercase() {
                // Mot composé : trait d'union gardé, pas d'espace.
                out.push_str(line);
                continue;
            }
        }
        let last = out.chars().next_back().unwrap_or(' ');
        if !(is_cjk(last) && is_cjk(first)) {
            out.push(' ');
        }
        out.push_str(line);
    }
    out
}

/// Si `s` finit par « lettre + trait d'union », renvoie la longueur sans le
/// trait d'union et s'il s'agit d'un trait d'union conditionnel (U+00AD).
fn hyphen_stem(s: &str) -> Option<(usize, bool)> {
    let mut rev = s.char_indices().rev();
    let (idx, h) = rev.next()?;
    if !matches!(h, '-' | '\u{2010}' | '\u{00AD}') {
        return None;
    }
    let (_, before) = rev.next()?;
    before.is_alphabetic().then_some((idx, h == '\u{00AD}'))
}

/// Corrige les erreurs courantes de Tesseract sur du texte d'écran.
///
/// Voir les règles détaillées dans les fonctions auxiliaires ; chaque
/// correction n'est appliquée que dans un contexte non ambigu.
pub fn clean(text: &str) -> String {
    let mut s = String::with_capacity(text.len());
    for c in text.chars() {
        match LIGATURES.iter().find(|(l, _)| *l == c) {
            Some((_, rep)) => s.push_str(rep),
            None => s.push(c),
        }
    }

    // L'espace idéographique (U+3000) fait partie du texte CJK : on la garde.
    let raw: Vec<&str> = s
        .split(|c: char| c.is_whitespace() && c != '\u{3000}')
        .filter(|t| !t.is_empty())
        .collect();

    let mut tokens: Vec<String> = Vec::with_capacity(raw.len());
    for (i, tok) in raw.iter().enumerate() {
        if *tok == "|" {
            let next_is_follower = raw
                .get(i + 1)
                .map(|n| {
                    let core = n.trim_end_matches(|c: char| is_common_punct(c) && c != '\'');
                    I_FOLLOWERS.contains(&core.to_lowercase().as_str())
                })
                .unwrap_or(false);
            // En début de phrase, devant un verbe en minuscules (souvent au passé :
            // « | waited »), c'est aussi un « I ».
            let sentence_start =
                i == 0 || raw[i - 1].ends_with(['.', '!', '?', '"', '\u{201d}', '\u{2026}']);
            let next_is_verb_like = raw.get(i + 1).is_some_and(|n| {
                let core: String = n.chars().take_while(|c| c.is_alphabetic()).collect();
                core.len() >= 3
                    && core.chars().all(|c| c.is_ascii_lowercase())
                    && (core.ends_with("ed") || core.ends_with("ll"))
            });
            let is_i = next_is_follower || (sentence_start && next_is_verb_like);
            tokens.push(if is_i { "I" } else { "|" }.to_string());
            continue;
        }
        tokens.push(fix_token(tok));
    }

    // Jetons parasites au milieu du texte.
    tokens.retain(|t| !t.is_empty() && !is_junk_token(t));

    // Ponctuation orpheline en début et en fin de paragraphe.
    let start = tokens
        .iter()
        .position(|t| !is_symbol_only(t) || start_punct_ok(t))
        .unwrap_or(tokens.len());
    let end = tokens
        .iter()
        .rposition(|t| !is_symbol_only(t) || end_punct_ok(t))
        .map_or(start, |e| e + 1)
        .max(start);
    tokens[start..end].join(" ")
}

/// Corrections internes à un jeton (sans espace).
fn fix_token(tok: &str) -> String {
    if is_symbol_only(tok) {
        return tok.to_string();
    }
    let mut chars: Vec<char> = tok.chars().collect();
    fix_pipes(&mut chars);
    // Soulignements et accents graves collés aux bords.
    while chars.first().is_some_and(|c| matches!(c, '_' | '`')) {
        chars.remove(0);
    }
    while chars.last().is_some_and(|c| matches!(c, '_' | '`')) {
        chars.pop();
    }
    fix_digits(&mut chars);
    fix_elision(&mut chars);
    chars.into_iter().collect()
}

/// « I'obscurité » : un « l' » élidé lu comme un « I ». Les contractions anglaises
/// (I'm, I'll, I've, I'd) ne sont pas touchées.
fn fix_elision(chars: &mut [char]) {
    if chars.len() < 4 || chars[0] != 'I' || !matches!(chars[1], '\'' | '\u{2019}') {
        return;
    }
    let rest: String = chars[2..].iter().collect::<String>().to_lowercase();
    let english = ["m", "ll", "ve", "d", "s"]
        .iter()
        .any(|c| rest.trim_end_matches(|c: char| !c.is_alphabetic()) == *c);
    let vowel_start = rest
        .chars()
        .next()
        .is_some_and(|c| "aeiouyhàâäéèêëîïôöùûü".contains(c));
    if !english && vowel_start {
        chars[0] = 'l';
    }
}

/// Remplace la casse de `c` selon les lettres voisines : majuscule si les
/// deux voisins le sont, minuscule sinon.
fn pick_case(prev: char, next: char, lower: char, upper: char) -> char {
    if prev.is_uppercase() && next.is_uppercase() {
        upper
    } else {
        lower
    }
}

/// « | » mal lu à l'intérieur ou au bord d'un mot.
fn fix_pipes(chars: &mut Vec<char>) {
    if !chars.contains(&'|') {
        return;
    }
    // « |'m », « |'ll », « |t's », « |f »… → pronom / mot anglais en I.
    if chars[0] == '|' {
        let rest: String = chars[1..].iter().collect();
        let core = rest.trim_end_matches(|c: char| is_common_punct(c) && c != '\'' && c != '’');
        let apostrophe = (core.starts_with('\'') || core.starts_with('’'))
            && core.chars().count() > 1
            && core.chars().skip(1).all(char::is_alphabetic);
        if apostrophe || matches!(core, "t" | "f" | "n" | "s" | "t's" | "t’s") {
            chars[0] = 'I';
        }
    }
    // Groupes de « | » encadrés par des lettres → l (ou I en majuscules).
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '|' {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && chars[i] == '|' {
            i += 1;
        }
        if start > 0 && i < chars.len() {
            let (prev, next) = (chars[start - 1], chars[i]);
            if is_latin_letter(prev) && is_latin_letter(next) {
                let rep = pick_case(prev, next, 'l', 'I');
                chars[start..i].fill(rep);
            }
        }
    }
    // « | » restant collé au bord : « wil| » → « will », sinon supprimé.
    if chars.len() >= 3 && chars[chars.len() - 1] == '|' && chars[chars.len() - 2] == 'l' {
        let n = chars.len();
        if is_latin_letter(chars[n - 3]) {
            chars[n - 1] = 'l';
        }
    }
    while chars.first() == Some(&'|') {
        chars.remove(0);
    }
    while chars.last() == Some(&'|') {
        chars.pop();
    }
}

/// Chiffres confondus avec des lettres dans un mot alphabétique :
/// 0 → o/O, 1 → l/I, 5 → s/S. Appliqué par suite de caractères latins ou
/// chiffres, seulement si la suite compte au moins 3 lettres, au plus
/// 2 chiffres, tous parmi 0/1/5 et tous encadrés par des lettres.
fn fix_digits(chars: &mut [char]) {
    let mut i = 0;
    while i < chars.len() {
        if !(is_latin_letter(chars[i]) || chars[i].is_ascii_digit()) {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && (is_latin_letter(chars[i]) || chars[i].is_ascii_digit()) {
            i += 1;
        }
        fix_digit_run(&mut chars[start..i]);
    }
}

fn fix_digit_run(run: &mut [char]) {
    let letters = run.iter().filter(|c| is_latin_letter(**c)).count();
    let digits = run.len() - letters;
    if letters < 3 || digits == 0 || digits > 2 {
        return;
    }
    let first_ok = run.first().is_some_and(|c| is_latin_letter(*c));
    let last_ok = run.last().is_some_and(|c| is_latin_letter(*c));
    if !first_ok || !last_ok || run.iter().any(|c| matches!(c, '2'..='4' | '6'..='9')) {
        return;
    }
    // Majuscule après une minuscule (« Win10Pro ») : nom de produit, pas une faute.
    let first_lower = run.iter().position(|c| c.is_lowercase());
    if first_lower.is_some_and(|i| run[i..].iter().any(|c| c.is_uppercase())) {
        return;
    }
    // Les extrémités sont des lettres : chaque groupe de chiffres est encadré.
    let mut j = 0;
    while j < run.len() {
        if !run[j].is_ascii_digit() {
            j += 1;
            continue;
        }
        let start = j;
        while run[j].is_ascii_digit() {
            j += 1;
        }
        let (prev, next) = (run[start - 1], run[j]);
        for c in &mut run[start..j] {
            *c = match *c {
                '0' => pick_case(prev, next, 'o', 'O'),
                '1' => pick_case(prev, next, 'l', 'I'),
                _ => pick_case(prev, next, 's', 'S'),
            };
        }
    }
}

/// Heuristique : le mot Tesseract `word` (confiance `conf`, 0–100, négative
/// si inconnue) est-il du bruit ? Prudente : dans le doute, on garde.
pub fn is_garbage_word(word: &str, conf: f32) -> bool {
    let w = word.trim();
    if w.is_empty() {
        return true;
    }
    // Un « | » seul est souvent un « I » mal lu : `clean` décide d'après le contexte.
    if w.chars().any(is_cjk) || w == "|" {
        return false;
    }
    let total = w.chars().count();
    let alnum = w.chars().filter(|c| c.is_alphanumeric()).count();
    let odd = w
        .chars()
        .filter(|c| !c.is_alphanumeric() && !is_common_punct(*c))
        .count();

    if alnum == 0 {
        // Ponctuation seule : bruit si symbole inhabituel, mélange de
        // trois signes différents ou longue suite décorative (« ----- »).
        if odd > 0 {
            return true;
        }
        let mut distinct: Vec<char> = w.chars().collect();
        distinct.sort_unstable();
        distinct.dedup();
        return distinct.len() >= 3
            || (total > 3 && !w.chars().all(|c| matches!(c, '.' | '!' | '?' | '…')));
    }

    // Majoritairement des symboles inhabituels.
    if odd * 2 > total {
        return true;
    }

    // Traits verticaux mal lus : « lIlI », « iiii », « l1l1 »…
    if total >= 3
        && !w.chars().all(|c| c.is_ascii_digit())
        && w.chars()
            .all(|c| matches!(c, 'i' | 'l' | 'I' | '|' | '!' | '1'))
    {
        let is_word = matches!(w, "Ill" | "ill" | "ILL" | "III");
        if !is_word {
            return true;
        }
    }

    // Jeton très court et peu fiable qui n'est pas un vrai mot.
    if (0.0..60.0).contains(&conf) {
        let core = w.trim_matches(is_common_punct);
        let n = core.chars().count();
        if (1..=2).contains(&n) && core.chars().all(char::is_alphabetic) {
            if SHORT_WORDS.contains(&core.to_lowercase().as_str()) {
                return false;
            }
            if n == 2 && core.chars().all(char::is_uppercase) {
                // Abréviations d'interface : HP, MP, XP, OK…
                return false;
            }
            if n == 1 && core.chars().all(char::is_uppercase) && conf >= 30.0 {
                // Touche ou lettre isolée : « Press X ».
                return false;
            }
            return true;
        }
    }
    false
}

/// Proportion des caractères non blancs qui ne sont ni alphanumériques ni
/// de la ponctuation courante. Un bloc au-delà de ~0,3 est jugé illisible.
pub fn garbage_ratio(text: &str) -> f32 {
    let mut total = 0usize;
    let mut bad = 0usize;
    for c in text.chars().filter(|c| !c.is_whitespace()) {
        total += 1;
        if !c.is_alphanumeric() && !is_common_punct(c) {
            bad += 1;
        }
    }
    if total == 0 {
        0.0
    } else {
        bad as f32 / total as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    // --- join_lines ---

    #[test]
    fn join_simple_lines_with_single_space() {
        assert_eq!(
            join_lines(&lines(&["Hello  ", "  world", "again"])),
            "Hello world again"
        );
    }

    #[test]
    fn join_skips_empty_lines() {
        assert_eq!(join_lines(&lines(&["", "a", "   ", "b"])), "a b");
        assert_eq!(join_lines(&[]), "");
    }

    #[test]
    fn join_dehyphenates_lowercase_continuation() {
        assert_eq!(
            join_lines(&lines(&["better transla-", "tion here"])),
            "better translation here"
        );
        assert_eq!(join_lines(&lines(&["Über-", "setzung"])), "Übersetzung");
        assert_eq!(
            join_lines(&lines(&["trans\u{2010}", "lation"])),
            "translation"
        );
    }

    #[test]
    fn join_keeps_hyphen_before_uppercase_or_digit() {
        assert_eq!(join_lines(&lines(&["Jean-", "Pierre"])), "Jean-Pierre");
        assert_eq!(join_lines(&lines(&["Level-", "2 boss"])), "Level-2 boss");
    }

    #[test]
    fn join_soft_hyphen_always_removed() {
        assert_eq!(
            join_lines(&lines(&["Trans\u{00AD}", "Lation"])),
            "TransLation"
        );
    }

    #[test]
    fn join_standalone_dash_is_not_a_hyphenation() {
        assert_eq!(join_lines(&lines(&["Wait -", "what?"])), "Wait - what?");
        assert_eq!(join_lines(&lines(&["- Hi", "- Hello"])), "- Hi - Hello");
    }

    #[test]
    fn join_cjk_without_space() {
        assert_eq!(
            join_lines(&lines(&["今日は", "いい天気です。"])),
            "今日はいい天気です。"
        );
        assert_eq!(join_lines(&lines(&["开始游戏", "设置"])), "开始游戏设置");
        // CJK suivi de latin : espace normale.
        assert_eq!(join_lines(&lines(&["ゲーム", "Start"])), "ゲーム Start");
        // Le coréen garde ses espaces.
        assert_eq!(
            join_lines(&lines(&["안녕하세요", "세계"])),
            "안녕하세요 세계"
        );
    }

    // --- clean : bases ---

    #[test]
    fn clean_collapses_whitespace() {
        assert_eq!(clean("  Hello \t  world \n again "), "Hello world again");
        assert_eq!(clean(""), "");
        assert_eq!(clean("   "), "");
    }

    #[test]
    fn clean_normalizes_ligatures() {
        assert_eq!(
            clean("\u{FB01}le \u{FB02}ow e\u{FB00}ort o\u{FB03}ce ba\u{FB04}e"),
            "file flow effort office baffle"
        );
    }

    #[test]
    fn clean_keeps_correct_text_untouched() {
        for s in [
            "Press Start to continue.",
            "Voulez-vous sauvegarder ? Oui / Non",
            "Attention : la partie va commencer !",
            "« Bonjour », dit-il ; puis il partit…",
            "Möchten Sie das Spiel beenden?",
            "¿Quieres continuar? ¡Vamos!",
            "Version 1.2.3 - 4K HDR - MP3 x2",
            "The 1st and 2nd players, R2D2 and C3PO.",
            "Score: 1050 pts (+15%)",
            "It's John's sword - don't lose it.",
            "File | Edit",
            "- Who are you?",
            "Win10 COVID19 abc123 H1N1",
        ] {
            let expected = if s == "File | Edit" { "File Edit" } else { s };
            assert_eq!(clean(s), expected, "texte modifié : {s}");
        }
    }

    #[test]
    fn clean_cjk_passes_through() {
        for s in [
            "今日はいい天気です。",
            "开始游戏　设置",
            "「はい」・「いいえ」",
            "第1章 始まり",
        ] {
            assert_eq!(clean(s), s);
        }
    }

    #[test]
    fn clean_french_spacing_before_punctuation_kept() {
        assert_eq!(clean("Bonjour !"), "Bonjour !");
        assert_eq!(clean("Prêt ?"), "Prêt ?");
        assert_eq!(clean("Note :"), "Note :");
        assert_eq!(clean("Oui ; non"), "Oui ; non");
        assert_eq!(clean("Quoi ?!"), "Quoi ?!");
        assert_eq!(clean("« Salut »"), "« Salut »");
    }

    // --- clean : barre verticale ---

    #[test]
    fn clean_standalone_pipe_as_pronoun() {
        assert_eq!(clean("| am here"), "I am here");
        assert_eq!(clean("Yes, | think so."), "Yes, I think so.");
        assert_eq!(clean("|'m fine"), "I'm fine");
        assert_eq!(clean("|’ll go"), "I’ll go");
        assert_eq!(clean("|t's over"), "It's over");
        assert_eq!(clean("|f you"), "If you");
    }

    #[test]
    fn clean_pipe_inside_word() {
        assert_eq!(clean("he|lo"), "hello");
        assert_eq!(clean("he||o world"), "hello world");
        assert_eq!(clean("M|SSION"), "MISSION");
        assert_eq!(clean("wil| be"), "will be");
    }

    #[test]
    fn clean_pipe_stuck_to_edges_removed() {
        assert_eq!(clean("|Menu"), "Menu");
        assert_eq!(clean("Options|"), "Options");
    }

    // --- clean : chiffres / lettres ---

    #[test]
    fn clean_digit_letter_confusion() {
        assert_eq!(clean("Hello w0rld"), "Hello world");
        assert_eq!(clean("He1lo"), "Hello");
        assert_eq!(clean("F1LE"), "FILE");
        assert_eq!(clean("G00DS"), "GOODS");
        assert_eq!(clean("CA5H"), "CASH");
        assert_eq!(clean("A1ice"), "Alice");
        assert_eq!(clean("W0rld!"), "World!");
        assert_eq!(clean("\"c0ol\""), "\"cool\"");
        assert_eq!(clean("Mu5ic"), "Music");
    }

    #[test]
    fn clean_digit_fix_is_conservative() {
        for s in [
            "1st", "2nd", "4K", "x2", "MP3", "R2D2", "b0b", "l0l", "h0me5", "abc1def2", "x264",
            "a1b0c5d", "100", "3.14", "v1.0", "1080p", "2024", "1s", "Ab5",
        ] {
            assert_eq!(clean(s), s, "jeton modifié : {s}");
        }
    }

    // --- clean : symboles parasites ---

    #[test]
    fn clean_strips_edge_symbols() {
        assert_eq!(clean("‘ Hello"), "Hello");
        assert_eq!(clean("— Start game —"), "Start game");
        assert_eq!(clean("| Options |"), "Options");
        assert_eq!(clean("_ ~ Continue ® \\"), "Continue");
        assert_eq!(clean("Load game ;:"), "Load game");
        assert_eq!(clean(". , Hello"), "Hello");
        assert_eq!(clean("Hello -"), "Hello");
    }

    #[test]
    fn clean_keeps_meaningful_edge_punctuation() {
        assert_eq!(clean("- Hello"), "- Hello");
        assert_eq!(clean("– Salut."), "– Salut.");
        assert_eq!(clean("... and then"), "... and then");
        assert_eq!(clean("Wait..."), "Wait...");
        assert_eq!(clean("\" Quote \""), "\" Quote \"");
        assert_eq!(clean("¿ Qué ?"), "¿ Qué ?");
        assert_eq!(clean("Fin …"), "Fin …");
        assert_eq!(clean("(optional )"), "(optional )");
    }

    #[test]
    fn clean_drops_middle_junk_tokens() {
        assert_eq!(clean("New ~ game _ here"), "New game here");
        assert_eq!(clean("Start ‘ now"), "Start now");
        assert_eq!(clean("Yes — no"), "Yes — no");
        assert_eq!(clean("A & B = C"), "A & B = C");
    }

    #[test]
    fn clean_strips_attached_underscores() {
        assert_eq!(clean("_Continue_"), "Continue");
        assert_eq!(clean("snake_case"), "snake_case");
    }

    #[test]
    fn clean_only_junk_gives_empty() {
        assert_eq!(clean("| _ ~ — ;:"), "");
    }

    // --- is_garbage_word ---

    #[test]
    fn garbage_word_symbols() {
        assert!(is_garbage_word("", 90.0));
        assert!(is_garbage_word("~", 90.0));
        assert!(!is_garbage_word("|", 90.0), "décidé par clean");
        assert!(is_garbage_word("®", 95.0));
        assert!(is_garbage_word(";:,", 95.0));
        assert!(is_garbage_word("-----", 95.0));
        assert!(is_garbage_word("a|~", 95.0));
    }

    #[test]
    fn garbage_word_keeps_punctuation() {
        for p in [
            "!", "?", "-", "–", "…", "«", "»", ":", ";", "...", "?!", "&", "(", "%", "!!!!",
        ] {
            assert!(!is_garbage_word(p, 40.0), "ponctuation rejetée : {p}");
        }
    }

    #[test]
    fn garbage_word_vertical_strokes() {
        assert!(is_garbage_word("lIlI", 90.0));
        assert!(is_garbage_word("iiii", 90.0));
        assert!(is_garbage_word("l1l1", 90.0));
        assert!(is_garbage_word("IIII", 90.0));
        assert!(!is_garbage_word("III", 90.0));
        assert!(!is_garbage_word("Ill", 90.0));
        assert!(!is_garbage_word("ill", 90.0));
        assert!(!is_garbage_word("1111", 90.0));
        assert!(!is_garbage_word("I", 90.0));
    }

    #[test]
    fn garbage_word_low_confidence_short_tokens() {
        assert!(is_garbage_word("Ee", 30.0));
        assert!(is_garbage_word("q", 50.0));
        assert!(is_garbage_word("zx", 20.0));
        assert!(is_garbage_word("X", 10.0));
        for w in [
            "a", "I", "à", "y", "de", "A,", "je", "zu", "yo", "Où", "et.",
        ] {
            assert!(!is_garbage_word(w, 20.0), "mot réel rejeté : {w}");
        }
        // Abréviations, lettres isolées, nombres.
        assert!(!is_garbage_word("HP", 20.0));
        assert!(!is_garbage_word("X", 45.0));
        assert!(!is_garbage_word("4K", 20.0));
        assert!(!is_garbage_word("7", 20.0));
    }

    #[test]
    fn garbage_word_confident_or_unknown_kept() {
        assert!(!is_garbage_word("zx", 90.0));
        assert!(!is_garbage_word("q", -1.0));
        assert!(!is_garbage_word("Hello", 10.0));
        assert!(!is_garbage_word("開始", 5.0));
        assert!(!is_garbage_word("don't", 50.0));
    }

    // --- garbage_ratio ---

    #[test]
    fn garbage_ratio_values() {
        assert_eq!(garbage_ratio(""), 0.0);
        assert_eq!(garbage_ratio("   "), 0.0);
        assert_eq!(garbage_ratio("Hello, world! « Ça va ? »"), 0.0);
        assert_eq!(garbage_ratio("今日は、いい天気です。"), 0.0);
        assert_eq!(garbage_ratio("ab|~"), 0.5);
        assert!(garbage_ratio("~|_ ^\\ ¬ a") > 0.3);
        assert!(garbage_ratio("Score: 100% (+5) #1 @you") < 0.01);
    }

    #[test]
    fn pipe_at_sentence_start_before_past_verb() {
        assert_eq!(clean("Hi. | waited for hours."), "Hi. I waited for hours.");
        assert_eq!(clean("| walked home"), "I walked home");
        // Au milieu d'une phrase, on ne devine pas.
        assert_eq!(clean("File | saved"), "File saved");
    }

    #[test]
    fn elided_l_read_as_capital_i() {
        assert_eq!(clean("dans I'obscurité."), "dans l'obscurité.");
        assert_eq!(clean("I’homme"), "l’homme");
        assert_eq!(
            clean("I'm here, I'll go, I've seen, I'd say"),
            "I'm here, I'll go, I've seen, I'd say"
        );
        assert_eq!(
            clean("I'Tokyo"),
            "I'Tokyo",
            "majuscule : nom propre, on ne devine pas"
        );
    }

    #[test]
    fn real_hyphens_at_line_end_are_kept() {
        let j = |a: &str, b: &str| join_lines(&[a.to_string(), b.to_string()]);
        assert_eq!(
            j("Voulez-", "vous vraiment quitter ?"),
            "Voulez-vous vraiment quitter ?"
        );
        assert_eq!(j("Est-", "ce que tu viens ?"), "Est-ce que tu viens ?");
        assert_eq!(j("a well-", "known issue"), "a well-known issue");
        assert_eq!(j("transla-", "tion"), "translation");
    }

    #[test]
    fn short_french_words_and_product_names() {
        assert!(!is_garbage_word("au", 50.0));
        assert!(!is_garbage_word("ce", 50.0));
        assert_eq!(clean("Win10Pro"), "Win10Pro");
    }
}
