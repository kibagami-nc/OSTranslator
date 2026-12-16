use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde_json::json;

use crate::config::{Engine, TranslateConfig};
use crate::disk_cache::{self, DiskCache};
use crate::langdetect;
use crate::local_server::{self, NotReady, ServerState};
use std::sync::Arc;

/// Moteur de traduction : reçoit un lot de textes, renvoie les traductions dans le même ordre.
pub trait Translator: Send {
    fn translate(&self, texts: &[String]) -> Result<Vec<String>>;
}

/// `server` : état du serveur LibreTranslate local, s'il y en a un.
pub fn build(
    cfg: &TranslateConfig,
    server: Option<Arc<ServerState>>,
) -> Result<Box<dyn Translator>> {
    Ok(match cfg.engine {
        Engine::Debug => Box::new(DebugTranslator {
            target: cfg.target_lang.clone(),
        }),
        Engine::Deepl => Box::new(DeepL::new(cfg)?),
        Engine::Libretranslate => Box::new(LibreTranslate::new(cfg, server)?),
        Engine::Google => Box::new(Google::new(cfg)?),
    })
}

fn http_client() -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(concat!("OSTranslator/", env!("CARGO_PKG_VERSION")))
        .build()
        .context("création du client HTTP")
}

fn check_status(
    resp: reqwest::blocking::Response,
    service: &str,
) -> Result<reqwest::blocking::Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let body = resp.text().unwrap_or_default();
    let body: String = body.chars().take(200).collect();
    match status.as_u16() {
        401 | 403 => bail!("{service} : clé API refusée ({status})"),
        429 => bail!("{service} : trop de requêtes, ralentis capture.interval_ms ({status})"),
        456 => bail!("{service} : quota de caractères épuisé ({status})"),
        _ => bail!("{service} : erreur {status} {body}"),
    }
}

// ---------------------------------------------------------------------------

pub struct DebugTranslator {
    target: String,
}

impl Translator for DebugTranslator {
    fn translate(&self, texts: &[String]) -> Result<Vec<String>> {
        Ok(texts
            .iter()
            .map(|t| format!("[{}] {t}", self.target))
            .collect())
    }
}

// ---------------------------------------------------------------------------

pub struct DeepL {
    client: reqwest::blocking::Client,
    endpoint: String,
    key: String,
    source: Option<String>,
    target: String,
}

/// Les clés gratuites DeepL finissent par `:fx` et utilisent un autre domaine.
fn deepl_endpoint(key: &str) -> &'static str {
    if key.ends_with(":fx") {
        "https://api-free.deepl.com/v2/translate"
    } else {
        "https://api.deepl.com/v2/translate"
    }
}

fn deepl_target(lang: &str) -> String {
    match lang.to_ascii_lowercase().as_str() {
        "en" => "EN-US".into(),
        "pt" => "PT-BR".into(),
        "zh" => "ZH-HANS".into(),
        other => other.to_ascii_uppercase(),
    }
}

fn deepl_source(lang: &str) -> Option<String> {
    let l = lang.to_ascii_lowercase();
    if l == "auto" || l.is_empty() {
        return None;
    }
    // La langue source DeepL n'accepte pas de variante régionale.
    Some(
        l.split(['-', '_'])
            .next()
            .unwrap_or(&l)
            .to_ascii_uppercase(),
    )
}

impl DeepL {
    fn new(cfg: &TranslateConfig) -> Result<Self> {
        let key = cfg.resolved_api_key().ok_or_else(|| {
            anyhow!("clé DeepL manquante : translate.api_key ou variable DEEPL_API_KEY")
        })?;
        Ok(Self {
            client: http_client()?,
            endpoint: deepl_endpoint(&key).to_string(),
            key,
            source: deepl_source(&cfg.source_lang),
            target: deepl_target(&cfg.target_lang),
        })
    }
}

#[derive(Deserialize)]
struct DeepLResponse {
    translations: Vec<DeepLTranslation>,
}

#[derive(Deserialize)]
struct DeepLTranslation {
    text: String,
}

impl Translator for DeepL {
    fn translate(&self, texts: &[String]) -> Result<Vec<String>> {
        let mut out = Vec::with_capacity(texts.len());
        // DeepL accepte au plus 50 textes par requête.
        for chunk in texts.chunks(50) {
            let mut body = json!({ "text": chunk, "target_lang": self.target });
            if let Some(src) = &self.source {
                body["source_lang"] = json!(src);
            }
            let resp = self
                .client
                .post(&self.endpoint)
                .header("Authorization", format!("DeepL-Auth-Key {}", self.key))
                .json(&body)
                .send()
                .context("DeepL injoignable")?;
            let parsed: DeepLResponse = check_status(resp, "DeepL")?
                .json()
                .context("réponse DeepL invalide")?;
            if parsed.translations.len() != chunk.len() {
                bail!(
                    "DeepL : {} traductions reçues pour {} textes",
                    parsed.translations.len(),
                    chunk.len()
                );
            }
            out.extend(parsed.translations.into_iter().map(|t| t.text));
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------

pub struct LibreTranslate {
    client: reqwest::blocking::Client,
    url: String,
    key: Option<String>,
    source: String,
    target: String,
    server: Option<Arc<ServerState>>,
}

impl LibreTranslate {
    fn new(cfg: &TranslateConfig, server: Option<Arc<ServerState>>) -> Result<Self> {
        let local = local_server::local_url(cfg);
        let base = local
            .clone()
            .or_else(|| cfg.url.clone())
            .unwrap_or_else(|| format!("http://127.0.0.1:{}", cfg.server_port));
        let client = if local.is_some() {
            // Serveur local : jamais via un proxy, et la première traduction d'une
            // langue (chargement du modèle) peut être lente.
            reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(60))
                .no_proxy()
                .build()
                .context("création du client HTTP")?
        } else {
            http_client()?
        };
        Ok(Self {
            server,
            client,
            url: format!("{}/translate", base.trim_end_matches('/')),
            key: cfg.resolved_api_key(),
            source: cfg.source_lang.to_ascii_lowercase(),
            target: cfg.target_lang.to_ascii_lowercase(),
        })
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum LibreText {
    Many(Vec<String>),
    One(String),
}

#[derive(Deserialize)]
struct LibreResponse {
    #[serde(rename = "translatedText")]
    translated: LibreText,
}

impl Translator for LibreTranslate {
    fn translate(&self, texts: &[String]) -> Result<Vec<String>> {
        if let Some(st) = &self.server {
            if let Some(f) = st.failure() {
                bail!(f);
            }
            if !st.ready() {
                return Err(NotReady.into());
            }
        }
        let mut body = json!({
            "q": texts,
            "source": self.source,
            "target": self.target,
            "format": "text",
        });
        if let Some(k) = &self.key {
            body["api_key"] = json!(k);
        }
        let resp = self
            .client
            .post(&self.url)
            .json(&body)
            .send()
            .context("LibreTranslate injoignable")?;
        let parsed: LibreResponse = check_status(resp, "LibreTranslate")?
            .json()
            .context("réponse LibreTranslate invalide")?;
        let out = match parsed.translated {
            LibreText::Many(v) => v,
            LibreText::One(s) => vec![s],
        };
        if out.len() != texts.len() {
            bail!(
                "LibreTranslate : {} traductions reçues pour {} textes",
                out.len(),
                texts.len()
            );
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------

/// Google Traduction par son point d'accès public (celui des extensions de navigateur) :
/// gratuit, sans clé, bonne qualité. Non officiel : peut limiter un usage intensif.
pub struct Google {
    client: reqwest::blocking::Client,
    url: String,
}

const GOOGLE_URL: &str = "https://translate.googleapis.com/translate_a/t";
/// Caractères par requête (la requête part en POST, mais Google refuse les très gros lots).
const GOOGLE_MAX_CHARS: usize = 4000;

fn google_lang(lang: &str) -> String {
    let l = lang.trim().to_ascii_lowercase();
    match l.as_str() {
        "" | "auto" => "auto".into(),
        "zh" | "zh-cn" | "zh-hans" | "zh_cn" => "zh-CN".into(),
        "zh-tw" | "zh-hant" | "zh_tw" => "zh-TW".into(),
        "he" => "iw".into(),
        other => other.split(['-', '_']).next().unwrap_or(other).to_string(),
    }
}

/// Encodage `application/x-www-form-urlencoded`.
fn form_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Réponse : une traduction par texte, chaîne seule ou `[traduction, langue détectée]`.
fn parse_google(body: &str, expected: usize) -> Result<Vec<String>> {
    let v: serde_json::Value = serde_json::from_str(body).map_err(|_| {
        anyhow!("réponse Google invalide (limite de requêtes atteinte ? réessaie plus tard)")
    })?;
    let items = v
        .as_array()
        .ok_or_else(|| anyhow!("réponse Google inattendue"))?;
    let out: Vec<String> = items
        .iter()
        .filter_map(|it| match it {
            serde_json::Value::String(s) => Some(s.clone()),
            serde_json::Value::Array(a) => a.first().and_then(|s| s.as_str()).map(str::to_string),
            _ => None,
        })
        .collect();
    if out.len() != expected {
        bail!(
            "Google : {} traductions reçues pour {expected} textes",
            out.len()
        );
    }
    Ok(out)
}

impl Google {
    fn new(cfg: &TranslateConfig) -> Result<Self> {
        Ok(Self {
            client: http_client()?,
            url: format!(
                "{GOOGLE_URL}?client=gtx&sl={}&tl={}",
                google_lang(&cfg.source_lang),
                google_lang(&cfg.target_lang)
            ),
        })
    }
}

impl Translator for Google {
    fn translate(&self, texts: &[String]) -> Result<Vec<String>> {
        let mut out = Vec::with_capacity(texts.len());
        let mut start = 0;
        while start < texts.len() {
            // Lot borné en caractères (au moins un texte).
            let mut end = start + 1;
            let mut chars = texts[start].len();
            while end < texts.len() && chars + texts[end].len() <= GOOGLE_MAX_CHARS {
                chars += texts[end].len();
                end += 1;
            }
            let chunk = &texts[start..end];
            let body = chunk
                .iter()
                .map(|t| format!("q={}", form_encode(t)))
                .collect::<Vec<_>>()
                .join("&");
            let resp = self
                .client
                .post(&self.url)
                .header("Content-Type", "application/x-www-form-urlencoded")
                .body(body)
                .send()
                .context("Google Traduction injoignable")?;
            let text = check_status(resp, "Google")?
                .text()
                .context("réponse Google illisible")?;
            out.extend(parse_google(&text, chunk.len())?);
            start = end;
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------

/// Cache devant un moteur : un texte déjà vu n'est jamais retraduit. Quand il est
/// plein, les entrées les plus anciennes sont oubliées. Avec un [`DiskCache`], les
/// traductions survivent d'une session à l'autre.
pub struct CachedTranslator {
    inner: Box<dyn Translator>,
    cache: HashMap<String, String>,
    /// Ordre d'insertion des clés de `cache`, la plus ancienne en tête.
    order: VecDeque<String>,
    capacity: usize,
    disk: Option<DiskCache>,
    /// Langue cible : un texte déjà dans cette langue n'est pas envoyé au moteur.
    target: Option<String>,
}

impl CachedTranslator {
    pub fn new(inner: Box<dyn Translator>, capacity: usize) -> Self {
        Self {
            inner,
            cache: HashMap::new(),
            order: VecDeque::new(),
            capacity: capacity.max(1),
            disk: None,
            target: None,
        }
    }

    /// Cache selon la configuration : persistant sur disque si `persistent_cache`
    /// (sauf moteur `debug`), chargé avec les traductions des sessions précédentes.
    pub fn for_config(inner: Box<dyn Translator>, cfg: &TranslateConfig) -> Self {
        let capacity = disk_cache::DEFAULT_CAPACITY;
        let mut t = Self::new(inner, capacity);
        t.target = Some(cfg.target_lang.clone());
        if let Some((disk, entries)) = DiskCache::for_config(cfg, capacity) {
            for (src, dst) in entries {
                t.insert(src, dst);
            }
            t.disk = Some(disk);
        }
        t
    }

    /// Traduction déjà connue, sans appel réseau.
    pub fn cached(&self, text: &str) -> Option<&str> {
        self.cache.get(text).map(String::as_str)
    }

    fn insert(&mut self, src: String, dst: String) {
        if let Some(v) = self.cache.get_mut(&src) {
            *v = dst;
            return;
        }
        while self.cache.len() >= self.capacity {
            match self.order.pop_front() {
                Some(old) => {
                    self.cache.remove(&old);
                }
                None => break,
            }
        }
        self.order.push_back(src.clone());
        self.cache.insert(src, dst);
    }

    pub fn translate(&mut self, texts: &[String]) -> Result<Vec<String>> {
        let mut missing: Vec<String> = Vec::new();
        for t in texts {
            if self.cache.contains_key(t) || missing.contains(t) {
                continue;
            }
            // Déjà dans la langue cible : gardé tel quel, sans appel au moteur (ni disque).
            if self
                .target
                .as_deref()
                .is_some_and(|lang| langdetect::is_language(t, lang))
            {
                self.insert(t.clone(), t.clone());
                continue;
            }
            missing.push(t.clone());
        }
        // Résultat calculé avant l'insertion : un lot plus grand que la capacité
        // évincerait ses propres premières traductions.
        let mut fresh: HashMap<&str, &str> = HashMap::new();
        let translated = if missing.is_empty() {
            Vec::new()
        } else {
            self.inner.translate(&missing)?
        };
        for (src, dst) in missing.iter().zip(&translated) {
            fresh.insert(src, dst);
        }
        let out = texts
            .iter()
            .map(|t| {
                fresh
                    .get(t.as_str())
                    .map(|s| s.to_string())
                    .or_else(|| self.cache.get(t).cloned())
                    .unwrap_or_else(|| t.clone())
            })
            .collect();
        if !missing.is_empty() {
            let batch: Vec<(String, String)> = missing.into_iter().zip(translated).collect();
            if let Some(disk) = &mut self.disk {
                disk.append(&batch);
            }
            for (src, dst) in batch {
                self.insert(src, dst);
            }
        }
        Ok(out)
    }
}

/// Langues Tesseract correspondant à un code ISO 639-1.
pub fn tesseract_lang(iso: &str) -> &'static str {
    match iso
        .to_ascii_lowercase()
        .split(['-', '_'])
        .next()
        .unwrap_or("")
    {
        "fr" => "fra",
        "de" => "deu",
        "es" => "spa",
        "it" => "ita",
        "pt" => "por",
        "nl" => "nld",
        "pl" => "pol",
        "ru" => "rus",
        "uk" => "ukr",
        "tr" => "tur",
        "ar" => "ara",
        "zh" => "chi_sim",
        "ja" => "jpn",
        "ko" => "kor",
        "vi" => "vie",
        "th" => "tha",
        "id" => "ind",
        // Détectée d'après le texte lu (voir `langdetect`).
        "auto" | "" => "auto",
        _ => "eng",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    struct Counting(Arc<Mutex<Vec<Vec<String>>>>);
    impl Translator for Counting {
        fn translate(&self, texts: &[String]) -> Result<Vec<String>> {
            self.0.lock().unwrap().push(texts.to_vec());
            Ok(texts.iter().map(|t| t.to_uppercase()).collect())
        }
    }

    #[test]
    fn cache_only_sends_unknown_texts_once() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut t = CachedTranslator::new(Box::new(Counting(calls.clone())), 100);
        let a = vec![
            "hello".to_string(),
            "world".to_string(),
            "hello".to_string(),
        ];
        assert_eq!(t.translate(&a).unwrap(), ["HELLO", "WORLD", "HELLO"]);
        assert_eq!(
            t.translate(&["world".to_string(), "new".to_string()])
                .unwrap(),
            ["WORLD", "NEW"]
        );
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], ["hello", "world"]);
        assert_eq!(calls[1], ["new"]);
    }

    #[test]
    fn cache_evicts_oldest_entries_when_full() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut t = CachedTranslator::new(Box::new(Counting(calls.clone())), 2);
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(t.translate(&s(&["a", "b"])).unwrap(), ["A", "B"]);
        assert_eq!(t.translate(&s(&["c"])).unwrap(), ["C"]);
        assert_eq!(t.cached("a"), None);
        assert_eq!(t.cached("b"), Some("B"));
        assert_eq!(t.cached("c"), Some("C"));
        // Lot plus grand que la capacité : toutes les traductions sont renvoyées.
        assert_eq!(
            t.translate(&s(&["x", "y", "z", "x"])).unwrap(),
            ["X", "Y", "Z", "X"]
        );
        assert_eq!(t.cache.len(), 2);
        assert_eq!(t.order.len(), 2);
    }

    #[test]
    fn text_already_in_target_language_is_not_sent() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut t = CachedTranslator::new(Box::new(Counting(calls.clone())), 100);
        t.target = Some("fr".into());
        let texts = vec![
            "Voulez-vous vraiment quitter la partie ?".to_string(),
            "Press any key".to_string(),
        ];
        let out = t.translate(&texts).unwrap();
        assert_eq!(
            out,
            ["Voulez-vous vraiment quitter la partie ?", "PRESS ANY KEY"]
        );
        assert_eq!(
            calls.lock().unwrap().as_slice(),
            [vec!["Press any key".to_string()]]
        );
        assert!(
            t.cached("Voulez-vous vraiment quitter la partie ?")
                .is_some()
        );
    }

    #[test]
    fn deepl_language_codes() {
        assert_eq!(deepl_target("en"), "EN-US");
        assert_eq!(deepl_target("fr"), "FR");
        assert_eq!(deepl_target("zh"), "ZH-HANS");
        assert_eq!(deepl_source("auto"), None);
        assert_eq!(deepl_source("en-GB").as_deref(), Some("EN"));
        assert!(deepl_endpoint("abc:fx").contains("api-free"));
        assert!(!deepl_endpoint("abc").contains("api-free"));
    }

    #[test]
    fn libretranslate_accepts_both_response_shapes() {
        let many: LibreResponse = serde_json::from_str(r#"{"translatedText":["a","b"]}"#).unwrap();
        assert!(matches!(many.translated, LibreText::Many(v) if v.len() == 2));
        let one: LibreResponse = serde_json::from_str(r#"{"translatedText":"a"}"#).unwrap();
        assert!(matches!(one.translated, LibreText::One(_)));
    }

    #[test]
    fn google_request_and_responses() {
        assert_eq!(google_lang("auto"), "auto");
        assert_eq!(google_lang("zh"), "zh-CN");
        assert_eq!(google_lang("en-GB"), "en");
        assert_eq!(form_encode("Prêt ? a&b=c"), "Pr%C3%AAt+%3F+a%26b%3Dc");
        // Langue source fixée : chaînes seules.
        assert_eq!(
            parse_google(r#"["Bonjour le monde","Paramètres"]"#, 2).unwrap(),
            ["Bonjour le monde", "Paramètres"]
        );
        // Langue source « auto » : [traduction, langue détectée].
        assert_eq!(
            parse_google(r#"[["Bonjour","en"],["Salut","en"]]"#, 2).unwrap(),
            ["Bonjour", "Salut"]
        );
        assert!(parse_google(r#"["a"]"#, 2).is_err());
        assert!(parse_google("<html>sorry</html>", 1).is_err());
    }

    #[test]
    fn tesseract_language_mapping() {
        assert_eq!(tesseract_lang("zh"), "chi_sim");
        assert_eq!(tesseract_lang("en-US"), "eng");
        assert_eq!(tesseract_lang("auto"), "auto");
        assert_eq!(tesseract_lang("xx"), "eng");
    }
}
