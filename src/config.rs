use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Configuration exemple, embarquée dans le binaire (`--init-config`).
pub const EXAMPLE_CONFIG: &str = include_str!("../config.example.toml");

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub translate: TranslateConfig,
    pub ocr: OcrConfig,
    pub capture: CaptureConfig,
    pub overlay: OverlayConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Deepl,
    Libretranslate,
    /// Google Traduction, point d'accès public gratuit (sans clé).
    Google,
    /// Ne traduit pas : préfixe le texte avec la langue cible. Utile pour tester sans clé API.
    Debug,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TranslateConfig {
    pub engine: Engine,
    /// Code ISO 639-1 (`en`, `fr`, `zh`...) ou `auto`.
    pub source_lang: String,
    pub target_lang: String,
    /// Clé API. Sinon variables d'environnement `OSTRANSLATOR_API_KEY`, `DEEPL_API_KEY`.
    pub api_key: Option<String>,
    /// URL du serveur (LibreTranslate uniquement). Par défaut : serveur local.
    pub url: Option<String>,
    /// LibreTranslate : lancer un serveur local au démarrage et l'arrêter à la fermeture.
    pub local_server: bool,
    /// Commande du serveur local. Par défaut : celle installée par `--install-libretranslate`,
    /// sinon `libretranslate` dans le PATH.
    pub server_command: Option<String>,
    pub server_port: u16,
    /// Langues chargées par le serveur local (`en,ja,fr`). Par défaut : source et cible.
    pub server_languages: Option<String>,
    /// Délai maximal de démarrage (le premier lancement télécharge les modèles).
    pub server_timeout_s: u64,
    /// Garde les traductions sur disque d'une session à l'autre (sauf moteur `debug`).
    pub persistent_cache: bool,
    /// Menu de choix des langues source et cible au lancement de l'overlay.
    pub ask_at_start: bool,
}

impl Default for TranslateConfig {
    fn default() -> Self {
        Self {
            engine: Engine::Libretranslate,
            source_lang: "auto".into(),
            target_lang: "fr".into(),
            api_key: None,
            url: None,
            local_server: true,
            server_command: None,
            server_port: 5000,
            server_languages: None,
            server_timeout_s: 900,
            persistent_cache: true,
            ask_at_start: true,
        }
    }
}

impl TranslateConfig {
    pub fn resolved_api_key(&self) -> Option<String> {
        let from_cfg = self.api_key.clone().filter(|k| !k.trim().is_empty());
        from_cfg
            .or_else(|| env_nonempty("OSTRANSLATOR_API_KEY"))
            .or_else(|| match self.engine {
                Engine::Deepl => env_nonempty("DEEPL_API_KEY"),
                Engine::Libretranslate => env_nonempty("LIBRETRANSLATE_API_KEY"),
                Engine::Debug | Engine::Google => None,
            })
    }
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OcrConfig {
    /// Langues Tesseract (`eng`, `fra`, `eng+fra`, `chi_sim`...). Par défaut : déduit de `source_lang`.
    pub languages: Option<String>,
    pub tesseract_path: String,
    /// Mode de segmentation de page Tesseract (3 = auto, 11 = texte épars).
    pub psm: u8,
    /// Mots sous ce seuil de confiance (0-100) ignorés.
    pub min_confidence: f32,
    /// Agrandit l'image avant l'OCR. 0 = automatique : facteur choisi d'après la hauteur
    /// des lignes déjà lues. Sinon facteur fixe (2.0 aide pour le petit texte, plus de CPU).
    pub upscale: f32,
    /// Processus Tesseract lancés en parallèle sur les zones modifiées et sur les bandes
    /// d'une grande zone (0 = automatique).
    pub threads: usize,
}

impl Default for OcrConfig {
    fn default() -> Self {
        Self {
            languages: None,
            tesseract_path: "tesseract".into(),
            psm: 3,
            min_confidence: 45.0,
            upscale: 0.0,
            threads: 0,
        }
    }
}

impl OcrConfig {
    /// Nombre de processus Tesseract lancés en parallèle : `threads`, ou par défaut un par
    /// cœur moins un (pour la capture et l'interface), entre 1 et 4.
    pub fn worker_threads(&self) -> usize {
        match self.threads {
            0 => std::thread::available_parallelism()
                .map(|n| n.get().saturating_sub(1).clamp(1, 4))
                .unwrap_or(2),
            n => n.clamp(1, 16),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaptureMode {
    /// `exclude` si l'OS le permet (Windows), sinon `hide`.
    Auto,
    /// L'overlay est exclu de la capture par l'OS (Windows 10 2004+).
    Exclude,
    /// L'overlay est effacé quelques ms avant chaque capture (Linux, ou Windows ancien).
    Hide,
}

/// Rectangle de l'écran, en pixels physiques.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Region {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl std::str::FromStr for Region {
    type Err = String;

    /// Format `X,Y,LARGEUR,HAUTEUR`.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let parts: Vec<&str> = s.split(',').map(str::trim).collect();
        let err = || format!("zone invalide « {s} », format attendu X,Y,LARGEUR,HAUTEUR");
        if parts.len() != 4 {
            return Err(err());
        }
        let r = Region {
            x: parts[0].parse().map_err(|_| err())?,
            y: parts[1].parse().map_err(|_| err())?,
            w: parts[2].parse().map_err(|_| err())?,
            h: parts[3].parse().map_err(|_| err())?,
        };
        if r.w == 0 || r.h == 0 {
            return Err(err());
        }
        Ok(r)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptureConfig {
    /// Index de l'écran (voir `--list-monitors`). Par défaut : écran principal.
    pub monitor: Option<usize>,
    /// Ne traduire qu'une partie de l'écran (pixels physiques, relatifs à l'écran).
    /// Mode direct uniquement.
    pub region: Option<Region>,
    /// Mode direct : capture continue, suivi des blocs et OCR des seules zones modifiées.
    /// `false` : ancien mode, une passe complète toutes les `interval_ms`.
    pub live: bool,
    /// Images capturées par seconde en mode direct.
    pub fps: u32,
    /// Images par seconde quand l'écran est immobile depuis quelques secondes et que rien
    /// n'est à relire (économise le CPU) ; la cadence `fps` revient au premier changement.
    /// 0 = toujours `fps`.
    pub idle_fps: u32,
    /// L'écran doit rester immobile ce temps avant de relancer l'OCR (évite de lire en plein défilement).
    pub settle_ms: u64,
    /// Si l'écran ne se stabilise jamais (vidéo, animation), OCR forcé après ce délai.
    pub max_wait_ms: u64,
    /// Distance maximale (pixels) à laquelle un bloc est recherché d'une image à l'autre.
    pub track_radius: u32,
    /// Une zone modifiée plus petite que ce carré (pixels) est ignorée : curseur
    /// clignotant, icône animée, compteur de secondes.
    pub min_change_px: u32,
    /// Mode `hide` uniquement : relecture périodique sous les traductions (0 = jamais).
    /// L'intervalle double tant que rien ne change, jusqu'à 8 fois cette valeur.
    pub hide_refresh_ms: u64,
    /// Intervalle du mode non direct.
    pub interval_ms: u64,
    /// Fraction minimale de pixels échantillonnés qui doivent changer pour relancer l'OCR.
    pub change_threshold: f32,
    pub mode: CaptureMode,
    /// Délai entre l'effacement de l'overlay et la capture (mode `hide`).
    pub hide_delay_ms: u64,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            monitor: None,
            region: None,
            live: true,
            fps: 15,
            idle_fps: 4,
            settle_ms: 150,
            max_wait_ms: 800,
            track_radius: 240,
            min_change_px: 48,
            hide_refresh_ms: 2500,
            interval_ms: 1000,
            change_threshold: 0.003,
            mode: CaptureMode::Auto,
            hide_delay_ms: 120,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayConfig {
    /// Opacité du fond des blocs traduits (0.0 - 1.0).
    pub background_opacity: f32,
    pub font_scale: f32,
    pub hotkey_toggle: String,
    pub hotkey_quit: String,
    /// Choisir la zone à traduire à la souris (mode direct).
    pub hotkey_region: String,
    pub start_enabled: bool,
    /// Linux : ouvre l'overlay via X11/XWayland même sous Wayland
    /// (Wayland natif ne permet ni de positionner la fenêtre ni de la garder au premier plan).
    pub force_x11: bool,
    /// Glissement et fondu des traductions (sinon affichage instantané).
    pub animate: bool,
    /// Mode direct : loupe, un cadre transparent que l'on déplace et redimensionne, qui ne
    /// traduit que ce qu'il y a dessous. Sinon, couche transparente sur tout l'écran.
    /// Sans effet sous Wayland natif (`force_x11 = false`), où une fenêtre ne connaît pas
    /// sa position.
    pub loupe: bool,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            background_opacity: 1.0,
            font_scale: 1.0,
            hotkey_toggle: "Ctrl+Alt+T".into(),
            hotkey_quit: "Ctrl+Alt+Q".into(),
            hotkey_region: "Ctrl+Alt+R".into(),
            start_enabled: true,
            force_x11: true,
            animate: true,
            loupe: true,
        }
    }
}

pub fn default_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("ostranslator").join("config.toml"))
}

/// Charge la config. Un chemin explicite doit exister ; le chemin par défaut est optionnel.
pub fn load(explicit: Option<&Path>) -> Result<Config> {
    let (path, required) = match explicit {
        Some(p) => (Some(p.to_path_buf()), true),
        None => (default_path(), false),
    };
    let Some(path) = path else {
        return Ok(Config::default());
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            toml::from_str(&text).with_context(|| format!("config invalide : {}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !required => Ok(Config::default()),
        Err(e) => Err(e).with_context(|| format!("lecture impossible : {}", path.display())),
    }
}

/// Écrit la config exemple sans écraser un fichier existant.
pub fn write_example(path: &Path) -> Result<()> {
    if path.exists() {
        anyhow::bail!("{} existe déjà", path.display());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, EXAMPLE_CONFIG)?;
    Ok(())
}

/// Enregistre la config en conservant les commentaires du fichier existant.
///
/// Les valeurs sont remplacées une à une dans le document d'origine (la décoration :
/// commentaires, espaces, est gardée), les clés devenues `None` sont supprimées.
/// Sans fichier existant, on part de la config exemple pour garder ses commentaires d'aide.
/// Écriture atomique : fichier temporaire dans le même dossier, puis renommage.
pub fn save(path: &Path, cfg: &Config) -> Result<()> {
    let existing = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => EXAMPLE_CONFIG.to_string(),
        Err(e) => {
            return Err(e).with_context(|| format!("lecture impossible : {}", path.display()));
        }
    };
    let text = merge_into(&existing, cfg)
        .with_context(|| format!("config invalide : {}", path.display()))?;

    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("création impossible : {}", parent.display()))?;
    }
    let file_name = path
        .file_name()
        .context("chemin de configuration sans nom de fichier")?
        .to_string_lossy();
    let tmp = path.with_file_name(format!(".{file_name}.{}.tmp", std::process::id()));
    let write = || -> std::io::Result<()> {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        anyhow::Error::new(e).context(format!("écriture impossible : {}", path.display()))
    })
}

/// Fusionne `cfg` dans le document TOML `existing` et renvoie le texte obtenu.
fn merge_into(existing: &str, cfg: &Config) -> Result<String> {
    let mut doc: toml_edit::DocumentMut = existing.parse()?;
    let mut new: toml_edit::DocumentMut = toml::to_string(cfg)?.parse()?;
    shorten_floats(new.as_table_mut());
    merge_table(doc.as_table_mut(), new.as_table(), 0);
    Ok(doc.to_string())
}

/// Les champs `f32` passent par `f64` à la sérialisation (0.003 devient 0.003000000026…) :
/// on revient à l'écriture la plus courte du `f32`.
fn shorten_floats(table: &mut toml_edit::Table) {
    fn value(v: &mut toml_edit::Value) {
        match v {
            toml_edit::Value::Float(f) => {
                let short = (*f.value() as f32)
                    .to_string()
                    .parse()
                    .unwrap_or(*f.value());
                *v = toml_edit::Value::from(short);
            }
            toml_edit::Value::InlineTable(t) => t.iter_mut().for_each(|(_, v)| value(v)),
            toml_edit::Value::Array(a) => a.iter_mut().for_each(value),
            _ => {}
        }
    }
    for (_, item) in table.iter_mut() {
        match item {
            toml_edit::Item::Value(v) => value(v),
            toml_edit::Item::Table(t) => shorten_floats(t),
            _ => {}
        }
    }
}

/// `depth` 0 = racine (les tables y sont des sections `[x]`) ; plus bas, les tables
/// imbriquées (`region`) sont écrites en ligne.
fn merge_table(old: &mut toml_edit::Table, new: &toml_edit::Table, depth: usize) {
    // Clés disparues (Option à None) : supprimées, leurs commentaires restent en place.
    let gone: Vec<String> = old
        .iter()
        .map(|(k, _)| k.to_string())
        .filter(|k| !new.contains_key(k))
        .collect();
    for key in gone {
        remove_keep_comments(old, &key);
    }

    for (key, item) in new.iter() {
        match (old.get_mut(key), item) {
            (Some(toml_edit::Item::Table(o)), toml_edit::Item::Table(n)) => {
                merge_table(o, n, depth + 1)
            }
            (
                Some(toml_edit::Item::Value(toml_edit::Value::InlineTable(o))),
                toml_edit::Item::Table(n),
            ) => {
                let mut sub = o.clone().into_table();
                merge_table(&mut sub, n, depth + 1);
                let decor = o.decor().clone();
                *o = sub.into_inline_table();
                *o.decor_mut() = decor;
            }
            (Some(toml_edit::Item::Value(o)), toml_edit::Item::Value(n)) => {
                let decor = o.decor().clone();
                *o = n.clone();
                *o.decor_mut() = decor;
            }
            (_, toml_edit::Item::Table(n)) if depth > 0 => {
                let mut inline = n.clone().into_inline_table();
                inline.fmt();
                insert_or_replace(old, key, toml_edit::Item::Value(inline.into()));
            }
            (_, n) => insert_or_replace(old, key, n.clone()),
        }
    }
}

fn insert_or_replace(table: &mut toml_edit::Table, key: &str, item: toml_edit::Item) {
    match table.get_mut(key) {
        Some(slot) => *slot = item,
        None => {
            table.insert(key, item);
        }
    }
}

/// Retire `key` de la table ; les commentaires qui la précédaient sont rattachés à la
/// clé suivante (la valeur n'est pas recopiée : elle peut être une clé API).
/// Dernière clé de la table : ses commentaires disparaissent avec elle.
fn remove_keep_comments(table: &mut toml_edit::Table, key: &str) {
    let keys: Vec<String> = table.iter().map(|(k, _)| k.to_string()).collect();
    let next = keys
        .iter()
        .position(|k| k == key)
        .and_then(|i| keys.get(i + 1).cloned());
    let prefix = table
        .key(key)
        .and_then(|k| k.leaf_decor().prefix())
        .and_then(|p| p.as_str())
        .unwrap_or("")
        .to_string();
    table.remove(key);
    if let Some(next) = next
        && let Some(mut k) = table.key_mut(&next)
    {
        let old_prefix = k
            .leaf_decor()
            .prefix()
            .and_then(|p| p.as_str())
            .unwrap_or("")
            .to_string();
        k.leaf_decor_mut()
            .set_prefix(format!("{prefix}{old_prefix}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_config_parses_and_matches_defaults() {
        let parsed: Config = toml::from_str(EXAMPLE_CONFIG).expect("config.example.toml invalide");
        let def = Config::default();
        assert_eq!(parsed.translate.engine, def.translate.engine);
        assert_eq!(parsed.translate.target_lang, def.translate.target_lang);
        assert_eq!(parsed.translate.local_server, def.translate.local_server);
        assert_eq!(parsed.translate.ask_at_start, def.translate.ask_at_start);
        assert_eq!(parsed.translate.server_port, def.translate.server_port);
        assert_eq!(
            parsed.translate.server_timeout_s,
            def.translate.server_timeout_s
        );
        assert_eq!(parsed.ocr.psm, def.ocr.psm);
        assert_eq!(parsed.ocr.upscale, def.ocr.upscale);
        assert_eq!(parsed.overlay.force_x11, def.overlay.force_x11);
        assert_eq!(parsed.overlay.loupe, def.overlay.loupe);
        assert_eq!(parsed.capture.interval_ms, def.capture.interval_ms);
        assert_eq!(parsed.capture.mode, def.capture.mode);
        assert_eq!(parsed.overlay.hotkey_toggle, def.overlay.hotkey_toggle);
        assert_eq!(parsed.overlay.animate, def.overlay.animate);
        assert_eq!(parsed.overlay.hotkey_region, def.overlay.hotkey_region);
        assert_eq!(parsed.capture.live, def.capture.live);
        assert_eq!(parsed.capture.fps, def.capture.fps);
        assert_eq!(parsed.capture.idle_fps, def.capture.idle_fps);
        assert_eq!(parsed.capture.settle_ms, def.capture.settle_ms);
        assert_eq!(parsed.capture.max_wait_ms, def.capture.max_wait_ms);
        assert_eq!(parsed.capture.track_radius, def.capture.track_radius);
        assert_eq!(parsed.capture.min_change_px, def.capture.min_change_px);
        assert_eq!(parsed.capture.hide_refresh_ms, def.capture.hide_refresh_ms);
        assert_eq!(parsed.ocr.threads, def.ocr.threads);
    }

    #[test]
    fn partial_config_uses_defaults() {
        let cfg: Config = toml::from_str("[translate]\ntarget_lang = \"en\"\n").unwrap();
        assert_eq!(cfg.translate.target_lang, "en");
        assert_eq!(cfg.capture.interval_ms, 1000);
    }

    #[test]
    fn region_parses_from_toml_and_cli() {
        let cfg: Config =
            toml::from_str("[capture]\nregion = { x = 0, y = 800, w = 1920, h = 280 }\n").unwrap();
        let expected = Region {
            x: 0,
            y: 800,
            w: 1920,
            h: 280,
        };
        assert_eq!(cfg.capture.region, Some(expected));
        assert_eq!("0, 800,1920,280".parse::<Region>(), Ok(expected));
        assert!("1,2,3".parse::<Region>().is_err());
        assert!("1,2,0,4".parse::<Region>().is_err());
    }

    #[test]
    fn engine_names_are_lowercase() {
        let cfg: Config = toml::from_str("[translate]\nengine = \"libretranslate\"\n").unwrap();
        assert_eq!(cfg.translate.engine, Engine::Libretranslate);
    }

    fn temp_path(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ostranslator-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("sous-dossier").join("config.toml")
    }

    #[test]
    fn save_round_trip_keeps_values() {
        let path = temp_path("roundtrip");
        let mut cfg = Config::default();
        cfg.translate.engine = Engine::Deepl;
        cfg.translate.target_lang = "ja".into();
        cfg.translate.api_key = Some("clé-secrète".into());
        cfg.capture.monitor = Some(1);
        cfg.capture.fps = 24;
        cfg.capture.mode = CaptureMode::Hide;
        cfg.capture.change_threshold = 0.005;
        cfg.ocr.languages = Some("eng+jpn".into());
        cfg.ocr.upscale = 1.7;
        cfg.overlay.background_opacity = 0.73;
        cfg.overlay.hotkey_toggle = "Ctrl+Shift+P".into();
        save(&path, &cfg).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("change_threshold = 0.005\n"), "{text}");
        assert!(text.contains("background_opacity = 0.73\n"), "{text}");

        let back = load(Some(&path)).unwrap();
        assert_eq!(back.translate.engine, Engine::Deepl);
        assert_eq!(back.translate.target_lang, "ja");
        assert_eq!(back.translate.api_key.as_deref(), Some("clé-secrète"));
        assert_eq!(back.capture.monitor, Some(1));
        assert_eq!(back.capture.fps, 24);
        assert_eq!(back.capture.mode, CaptureMode::Hide);
        assert_eq!(back.capture.change_threshold, 0.005);
        assert_eq!(back.ocr.languages.as_deref(), Some("eng+jpn"));
        assert_eq!(back.ocr.upscale, 1.7);
        assert_eq!(back.overlay.background_opacity, 0.73);
        assert_eq!(back.overlay.hotkey_toggle, "Ctrl+Shift+P");
        // Pas de fichier temporaire oublié.
        let entries = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
        assert_eq!(entries, 1);
        let _ = std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn save_keeps_comments() {
        let path = temp_path("comments");
        // Fichier absent : on part de l'exemple, commentaires d'aide compris.
        let mut cfg = Config::default();
        save(&path, &cfg).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# libretranslate | google | deepl | debug"));
        assert!(text.contains("# auto | exclude | hide"));

        std::fs::write(
            &path,
            "# en-tête perso\n[translate]\n# ma langue préférée\ntarget_lang = \"de\" # fin de ligne\n",
        )
        .unwrap();
        cfg.translate.target_lang = "es".into();
        save(&path, &cfg).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# en-tête perso\n[translate]\n# ma langue préférée\n"));
        assert!(
            text.contains("target_lang = \"es\" # fin de ligne\n"),
            "{text}"
        );
        assert_eq!(load(Some(&path)).unwrap().translate.target_lang, "es");
        let _ = std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn save_none_removes_key() {
        let path = temp_path("none");
        let mut cfg = Config::default();
        cfg.translate.api_key = Some("abc".into());
        cfg.capture.monitor = Some(2);
        save(&path, &cfg).unwrap();
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("api_key = \"abc\"")
        );

        cfg.translate.api_key = None;
        cfg.capture.monitor = None;
        save(&path, &cfg).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.lines().any(|l| l.starts_with("api_key")), "{text}");
        assert!(!text.lines().any(|l| l.starts_with("monitor")), "{text}");
        // Le commentaire qui précédait la clé est conservé.
        assert!(text.contains("# Clé API (ou variable d'environnement"));
        let back = load(Some(&path)).unwrap();
        assert_eq!(back.translate.api_key, None);
        assert_eq!(back.capture.monitor, None);
        let _ = std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn save_region_as_inline_table() {
        let path = temp_path("region");
        let mut cfg = Config::default();
        let region = Region {
            x: 10,
            y: 800,
            w: 1920,
            h: 280,
        };
        cfg.capture.region = Some(region);
        save(&path, &cfg).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("[capture.region]"), "{text}");
        assert!(
            text.contains("region = { x = 10, y = 800, w = 1920, h = 280 }"),
            "{text}"
        );
        assert_eq!(load(Some(&path)).unwrap().capture.region, Some(region));

        // Modification d'une zone déjà écrite en ligne.
        cfg.capture.region = Some(Region { x: 0, ..region });
        save(&path, &cfg).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("[capture.region]"), "{text}");
        assert_eq!(
            load(Some(&path)).unwrap().capture.region,
            Some(Region { x: 0, ..region })
        );

        cfg.capture.region = None;
        save(&path, &cfg).unwrap();
        assert_eq!(load(Some(&path)).unwrap().capture.region, None);
        let _ = std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
    }
}
