//! Cache de traductions persistant : un texte traduit lors d'une session précédente
//! n'est plus jamais envoyé au réseau.
//!
//! Un fichier par combinaison moteur + langue source + langue cible
//! (`<cache>/ostranslator/deepl_auto_fr.jsonl`), une entrée par ligne au format JSON
//! `["source","traduction"]` : tabulations et retours à la ligne sont échappés.
//! Le fichier est en ajout seul ; il est compacté au chargement quand il dépasse
//! deux fois la capacité. Un fichier illisible ou corrompu n'empêche jamais de
//! démarrer : on continue avec le cache en mémoire.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use crate::config::{Engine, TranslateConfig};

/// Nombre maximal d'entrées gardées (en mémoire comme sur disque).
pub const DEFAULT_CAPACITY: usize = 20_000;

pub struct DiskCache {
    path: PathBuf,
    /// `None` après une erreur d'écriture : le cache continue en mémoire seulement.
    /// (Le fichier est rouvert à chaque écriture, voir [`DiskCache::append`].)
    file: Option<File>,
}

impl DiskCache {
    /// Cache correspondant à la configuration, avec les entrées déjà connues (les plus
    /// anciennes d'abord). `None` si désactivé, pour le moteur `debug`, ou sans dossier
    /// de cache.
    pub fn for_config(
        cfg: &TranslateConfig,
        capacity: usize,
    ) -> Option<(Self, Vec<(String, String)>)> {
        if !cfg.persistent_cache || cfg.engine == Engine::Debug {
            return None;
        }
        let Some(base) = dirs::cache_dir() else {
            tracing::warn!(
                "dossier de cache introuvable : cache de traduction en mémoire seulement"
            );
            return None;
        };
        let key = cache_key(cfg.engine, &cfg.source_lang, &cfg.target_lang);
        Some(Self::open(&base.join("ostranslator"), &key, capacity))
    }

    /// Ouvre (ou crée) `<dir>/<key>.jsonl` et renvoie au plus `capacity` entrées,
    /// les plus récentes, dans l'ordre d'insertion.
    pub fn open(dir: &Path, key: &str, capacity: usize) -> (Self, Vec<(String, String)>) {
        let path = dir.join(format!("{key}.jsonl"));
        let Loaded {
            entries,
            lines,
            mut truncated,
        } = load(&path, capacity);
        if lines > capacity.saturating_mul(2) {
            match rewrite(&path, &entries) {
                Ok(()) => {
                    truncated = false;
                    tracing::debug!(
                        "cache de traduction compacté : {lines} lignes -> {} ({})",
                        entries.len(),
                        path.display()
                    )
                }
                Err(e) => tracing::warn!("compactage de {} impossible : {e}", path.display()),
            }
        }
        let file = fs::create_dir_all(dir)
            .and_then(|()| OpenOptions::new().create(true).append(true).open(&path));
        // Arrêt brutal pendant une écriture : terminer la ligne tronquée pour que la
        // prochaine entrée ne s'y colle pas.
        let file = file.and_then(|mut f| {
            if truncated {
                f.write_all(b"\n")?;
            }
            Ok(f)
        });
        let file = match file {
            Ok(f) => Some(f),
            Err(e) => {
                tracing::warn!(
                    "cache de traduction {} inaccessible : {e} (cache en mémoire seulement)",
                    path.display()
                );
                None
            }
        };
        if !entries.is_empty() {
            tracing::debug!(
                "{} traductions chargées depuis {}",
                entries.len(),
                path.display()
            );
        }
        (Self { path, file }, entries)
    }

    /// Ajoute un lot de traductions en fin de fichier, en une seule écriture.
    ///
    /// Le fichier est rouvert à chaque lot : si une autre instance de l'application l'a
    /// compacté (remplacé) entre-temps, on écrit dans le nouveau et pas dans l'ancien,
    /// supprimé. Une seule écriture `O_APPEND` évite que deux instances mêlent leurs lignes.
    pub fn append(&mut self, entries: &[(String, String)]) {
        if self.file.is_none() || entries.is_empty() {
            return;
        }
        let mut buf = String::new();
        for (src, dst) in entries {
            buf.push_str(&encode(src, dst));
            buf.push('\n');
        }
        let result = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .and_then(|mut f| f.write_all(buf.as_bytes()));
        if let Err(e) = result {
            tracing::warn!(
                "écriture dans {} impossible : {e} (cache en mémoire seulement)",
                self.path.display()
            );
            self.file = None;
        }
    }
}

/// Nom de fichier sûr pour la combinaison moteur + langues.
fn cache_key(engine: Engine, source: &str, target: &str) -> String {
    let clean = |s: &str| -> String {
        let s: String = s
            .trim()
            .to_ascii_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        if s.is_empty() { "auto".into() } else { s }
    };
    let engine = format!("{engine:?}").to_ascii_lowercase();
    format!("{engine}_{}_{}", clean(source), clean(target))
}

fn encode(src: &str, dst: &str) -> String {
    serde_json::to_string(&(src, dst)).expect("sérialisation d'un couple de chaînes")
}

/// Contenu lu sur disque.
struct Loaded {
    entries: Vec<(String, String)>,
    /// Lignes non vides lues (valides ou non).
    lines: usize,
    /// La dernière ligne est tronquée (pas de saut de ligne final).
    truncated: bool,
}

fn load(path: &Path, capacity: usize) -> Loaded {
    let empty = Loaded {
        entries: Vec::new(),
        lines: 0,
        truncated: false,
    };
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return empty,
        Err(e) => {
            tracing::warn!("lecture de {} impossible : {e}", path.display());
            return empty;
        }
    };
    let mut all: Vec<(String, String)> = Vec::new();
    let mut lines = 0usize;
    let mut corrupt = 0usize;
    for line in bytes.split(|&b| b == b'\n') {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        lines += 1;
        match serde_json::from_slice::<(String, String)>(line) {
            Ok(entry) => all.push(entry),
            Err(_) => corrupt += 1,
        }
    }
    if corrupt > 0 {
        tracing::warn!(
            "{corrupt} lignes corrompues ignorées dans {}",
            path.display()
        );
    }
    Loaded {
        entries: keep_recent(all, capacity),
        lines,
        truncated: bytes.last().is_some_and(|&b| b != b'\n'),
    }
}

/// Garde la dernière occurrence de chaque texte, au plus `capacity` entrées, les plus
/// récentes, dans l'ordre d'insertion.
fn keep_recent(all: Vec<(String, String)>, capacity: usize) -> Vec<(String, String)> {
    let mut seen = HashSet::new();
    let mut kept = Vec::new();
    for (src, dst) in all.into_iter().rev() {
        if kept.len() >= capacity {
            break;
        }
        if seen.insert(src.clone()) {
            kept.push((src, dst));
        }
    }
    kept.reverse();
    kept
}

/// Réécrit le fichier via un fichier temporaire, pour ne jamais le laisser à moitié écrit.
fn rewrite(path: &Path, entries: &[(String, String)]) -> std::io::Result<()> {
    // Nom propre au processus : deux instances qui compactent en même temps ne
    // s'écrasent pas leur fichier temporaire.
    let tmp = path.with_extension(format!("jsonl.{}.tmp", std::process::id()));
    {
        let mut w = BufWriter::new(File::create(&tmp)?);
        for (src, dst) in entries {
            writeln!(w, "{}", encode(src, dst))?;
        }
        w.flush()?;
    }
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Dossier temporaire propre au test, supprimé à la fin.
    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            static N: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "ostranslator-test-{name}-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&dir);
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn pair(a: &str, b: &str) -> (String, String) {
        (a.to_string(), b.to_string())
    }

    #[test]
    fn round_trip() {
        let tmp = TempDir::new("round-trip");
        let (mut c, loaded) = DiskCache::open(&tmp.0, "deepl_en_fr", 100);
        assert!(loaded.is_empty());
        c.append(&[pair("hello", "bonjour"), pair("world", "monde")]);
        c.append(&[pair("cat", "chat")]);
        drop(c);
        let (_, loaded) = DiskCache::open(&tmp.0, "deepl_en_fr", 100);
        assert_eq!(
            loaded,
            [
                pair("hello", "bonjour"),
                pair("world", "monde"),
                pair("cat", "chat")
            ]
        );
    }

    #[test]
    fn escapes_tabs_newlines_and_quotes() {
        let tmp = TempDir::new("escape");
        let tricky = pair("a\tb\nc \"q\" \\ \r é", "x\ny\t\"z\"");
        let (mut c, _) = DiskCache::open(&tmp.0, "k", 10);
        c.append(std::slice::from_ref(&tricky));
        drop(c);
        let text = fs::read_to_string(tmp.0.join("k.jsonl")).unwrap();
        assert_eq!(text.lines().count(), 1);
        let (_, loaded) = DiskCache::open(&tmp.0, "k", 10);
        assert_eq!(loaded, [tricky]);
    }

    #[test]
    fn skips_corrupted_lines() {
        let tmp = TempDir::new("corrupt");
        fs::create_dir_all(&tmp.0).unwrap();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"[\"a\",\"A\"]\n");
        bytes.extend_from_slice(b"pas du json\n");
        bytes.extend_from_slice(b"[\"seul\"]\n");
        bytes.extend_from_slice(&[0xff, 0xfe, b'\n']);
        bytes.extend_from_slice(b"\n[\"b\",\"B\"]\n");
        bytes.extend_from_slice(b"[\"c\",\"C"); // ligne tronquée (arrêt brutal)
        fs::write(tmp.0.join("k.jsonl"), bytes).unwrap();
        let (mut c, loaded) = DiskCache::open(&tmp.0, "k", 10);
        assert_eq!(loaded, [pair("a", "A"), pair("b", "B")]);
        // La ligne tronquée est terminée : la nouvelle entrée ne s'y colle pas.
        c.append(&[pair("d", "D")]);
        drop(c);
        let (_, loaded) = DiskCache::open(&tmp.0, "k", 10);
        assert_eq!(loaded, [pair("a", "A"), pair("b", "B"), pair("d", "D")]);
    }

    #[test]
    fn unreadable_location_falls_back_to_memory() {
        let tmp = TempDir::new("unreadable");
        fs::create_dir_all(&tmp.0).unwrap();
        // Un fichier à la place du dossier : impossible de créer le cache.
        let blocker = tmp.0.join("bloque");
        fs::write(&blocker, b"x").unwrap();
        let (mut c, loaded) = DiskCache::open(&blocker, "k", 10);
        assert!(loaded.is_empty());
        c.append(&[pair("a", "A")]); // ne doit pas paniquer
    }

    #[test]
    fn separate_files_per_language_pair() {
        let tmp = TempDir::new("keys");
        let fr = cache_key(Engine::Deepl, "en", "fr");
        let de = cache_key(Engine::Deepl, "en", "de");
        let lt = cache_key(Engine::Libretranslate, "en", "fr");
        assert_ne!(fr, de);
        assert_ne!(fr, lt);
        assert_eq!(cache_key(Engine::Deepl, "EN", "pt-BR"), "deepl_en_pt-br");
        assert_eq!(cache_key(Engine::Deepl, "../x", "fr"), "deepl_---x_fr");

        let (mut c, _) = DiskCache::open(&tmp.0, &fr, 10);
        c.append(&[pair("hello", "bonjour")]);
        let (mut c, loaded) = DiskCache::open(&tmp.0, &de, 10);
        assert!(loaded.is_empty());
        c.append(&[pair("hello", "hallo")]);
        assert_eq!(
            DiskCache::open(&tmp.0, &fr, 10).1,
            [pair("hello", "bonjour")]
        );
        assert_eq!(DiskCache::open(&tmp.0, &de, 10).1, [pair("hello", "hallo")]);
    }

    #[test]
    fn debug_engine_and_disabled_option_do_not_persist() {
        let cfg = TranslateConfig {
            engine: Engine::Debug,
            ..TranslateConfig::default()
        };
        assert!(DiskCache::for_config(&cfg, 10).is_none());
        let cfg = TranslateConfig {
            engine: Engine::Deepl,
            persistent_cache: false,
            ..TranslateConfig::default()
        };
        assert!(DiskCache::for_config(&cfg, 10).is_none());
    }

    #[test]
    fn keeps_most_recent_and_compacts() {
        let tmp = TempDir::new("evict");
        let (mut c, _) = DiskCache::open(&tmp.0, "k", 3);
        for i in 0..8 {
            c.append(&[pair(&format!("t{i}"), &format!("T{i}"))]);
        }
        // Une retraduction récente remonte en tête.
        c.append(&[pair("t2", "T2bis")]);
        drop(c);
        let (_, loaded) = DiskCache::open(&tmp.0, "k", 3);
        assert_eq!(
            loaded,
            [pair("t6", "T6"), pair("t7", "T7"), pair("t2", "T2bis")]
        );
        // 9 lignes > 2 x 3 : le fichier a été compacté.
        let text = fs::read_to_string(tmp.0.join("k.jsonl")).unwrap();
        assert_eq!(text.lines().count(), 3);
        let leftovers = fs::read_dir(&tmp.0)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .path()
                    .to_string_lossy()
                    .ends_with(".tmp")
            })
            .count();
        assert_eq!(leftovers, 0, "fichier temporaire laissé");
    }

    #[test]
    fn writes_survive_compaction_by_another_instance() {
        let tmp = TempDir::new("two");
        let (mut a, _) = DiskCache::open(&tmp.0, "k", 3);
        for i in 0..8 {
            a.append(&[pair(&format!("t{i}"), &format!("T{i}"))]);
        }
        // Seconde instance : compacte (remplace) le fichier.
        let (_b, _) = DiskCache::open(&tmp.0, "k", 3);
        a.append(&[pair("new", "NEW")]);
        let (_, loaded) = DiskCache::open(&tmp.0, "k", 3);
        assert!(loaded.contains(&pair("new", "NEW")), "{loaded:?}");
    }
}
