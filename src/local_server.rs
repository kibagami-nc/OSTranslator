//! Serveur LibreTranslate local : lancé au démarrage d'OSTranslator, arrêté à sa fermeture.
//!
//! Traduction hors ligne, sans clé ni compte. Le serveur est cherché dans l'environnement
//! Python dédié créé par `--install-libretranslate`, sinon dans le PATH. S'il tourne déjà
//! (lancé à la main ou par un autre programme), il est utilisé tel quel et n'est pas arrêté.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::config::{Engine, TranslateConfig};

/// État du serveur, partagé avec le client LibreTranslate.
#[derive(Default)]
pub struct ServerState {
    ready: AtomicBool,
    failure: Mutex<Option<String>>,
}

impl ServerState {
    pub fn ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    pub fn failure(&self) -> Option<String> {
        self.failure.lock().unwrap().clone()
    }

    /// État d'un serveur qui n'a pas pu être lancé : chaque traduction renverra `msg`.
    pub fn failed(msg: String) -> Arc<ServerState> {
        let st = ServerState::default();
        *st.failure.lock().unwrap() = Some(msg);
        Arc::new(st)
    }

    fn fail(&self, msg: String) {
        tracing::warn!("{msg}");
        *self.failure.lock().unwrap() = Some(msg);
    }
}

/// Erreur « pas encore prêt » : le moteur la signale sans alarme et réessaie bientôt.
#[derive(Debug)]
pub struct NotReady;

impl std::fmt::Display for NotReady {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "LibreTranslate démarre… (au premier lancement, téléchargement des modèles de langue)",
        )
    }
}

impl std::error::Error for NotReady {}

/// Processus serveur lancé par OSTranslator. Arrêté quand cette valeur est détruite.
pub struct LocalServer {
    child: Arc<Mutex<Option<Child>>>,
    pub state: Arc<ServerState>,
}

impl Drop for LocalServer {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.lock().unwrap().take() {
            tracing::info!("arrêt du serveur LibreTranslate local");
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Dossier de l'environnement Python créé par `--install-libretranslate`.
pub fn venv_dir() -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("ostranslator").join("libretranslate"))
}

fn venv_bin(name: &str) -> Option<PathBuf> {
    let dir = venv_dir()?;
    #[cfg(windows)]
    let path = dir.join("Scripts").join(format!("{name}.exe"));
    #[cfg(not(windows))]
    let path = dir.join("bin").join(name);
    path.exists().then_some(path)
}

fn log_path() -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("ostranslator").join("libretranslate.log"))
}

/// Adresse du serveur local, si la config en demande un.
pub fn local_url(cfg: &TranslateConfig) -> Option<String> {
    if cfg.engine != Engine::Libretranslate || !cfg.local_server {
        return None;
    }
    match &cfg.url {
        None => Some(format!("http://127.0.0.1:{}", cfg.server_port)),
        Some(u) if is_local(u) => Some(u.trim_end_matches('/').to_string()),
        Some(_) => None,
    }
}

fn is_local(url: &str) -> bool {
    let rest = url
        .trim_start_matches("http://")
        .trim_start_matches("https://");
    rest.starts_with("127.0.0.1") || rest.starts_with("localhost") || rest.starts_with("[::1]")
}

fn port_of(url: &str, default: u16) -> u16 {
    url.rsplit(':')
        .next()
        .and_then(|p| p.trim_end_matches('/').parse().ok())
        .unwrap_or(default)
}

fn client() -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(3))
        .no_proxy()
        .build()
        .context("création du client HTTP")
}

fn responds(client: &reqwest::blocking::Client, url: &str) -> bool {
    client
        .get(format!("{url}/languages"))
        .send()
        .is_ok_and(|r| r.status().is_success())
}

/// Langues à charger : la source et la cible (charger tous les modèles prend
/// plusieurs Go et de longues minutes au premier lancement).
pub fn server_languages(cfg: &TranslateConfig) -> String {
    if let Some(l) = cfg
        .server_languages
        .as_deref()
        .filter(|l| !l.trim().is_empty())
    {
        return l.replace(' ', "");
    }
    let src = cfg.source_lang.to_ascii_lowercase();
    let tgt = cfg.target_lang.to_ascii_lowercase();
    let src = if src == "auto" { "en".to_string() } else { src };
    if src == tgt {
        src
    } else {
        format!("{src},{tgt}")
    }
}

/// Lance le serveur local si la config en demande un et qu'il ne tourne pas déjà.
/// Ne bloque pas : la disponibilité est suivie dans un thread (`state`).
pub fn start(cfg: &TranslateConfig) -> Result<Option<LocalServer>> {
    let Some(url) = local_url(cfg) else {
        return Ok(None);
    };
    let state = Arc::new(ServerState::default());
    let http = client()?;
    if responds(&http, &url) {
        tracing::info!("LibreTranslate déjà lancé sur {url}, utilisé tel quel");
        state.ready.store(true, Ordering::Release);
        return Ok(Some(LocalServer {
            child: Arc::default(),
            state,
        }));
    }

    let program = cfg
        .server_command
        .clone()
        .filter(|c| !c.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| venv_bin("libretranslate"))
        .unwrap_or_else(|| PathBuf::from("libretranslate"));
    let port = port_of(&url, cfg.server_port);
    let langs = server_languages(cfg);

    let mut cmd = Command::new(&program);
    cmd.args(["--host", "127.0.0.1", "--port", &port.to_string()])
        .args(["--load-only", &langs])
        .arg("--disable-web-ui")
        .stdin(Stdio::null());
    match log_path().and_then(|p| {
        std::fs::create_dir_all(p.parent()?).ok()?;
        std::fs::File::create(&p).ok()
    }) {
        Some(log) => {
            let err = log.try_clone().ok();
            cmd.stdout(log);
            cmd.stderr(err.map(Stdio::from).unwrap_or_else(Stdio::null));
        }
        None => {
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => bail!(
            "LibreTranslate introuvable ({}). Installe-le avec `ostranslator --install-libretranslate`, \
             ou choisis un autre moteur (translate.engine).",
            program.display()
        ),
        Err(e) => {
            return Err(e).with_context(|| format!("lancement de {}", program.display()));
        }
    };
    tracing::info!(
        "serveur LibreTranslate local lancé ({}, langues {langs}), journal : {}",
        program.display(),
        log_path()
            .map(|p| p.display().to_string())
            .unwrap_or_default()
    );

    let child = Arc::new(Mutex::new(Some(child)));
    let server = LocalServer {
        child: child.clone(),
        state: state.clone(),
    };
    let timeout = Duration::from_secs(cfg.server_timeout_s.max(5));
    std::thread::Builder::new()
        .name("ostranslator-libretranslate".into())
        .spawn(move || watch_startup(http, url, state, timeout, child))
        .context("thread de surveillance LibreTranslate")?;
    Ok(Some(server))
}

fn watch_startup(
    http: reqwest::blocking::Client,
    url: String,
    state: Arc<ServerState>,
    timeout: Duration,
    child: Arc<Mutex<Option<Child>>>,
) {
    let started = Instant::now();
    loop {
        if responds(&http, &url) {
            tracing::info!("LibreTranslate prêt en {:?}", started.elapsed());
            state.ready.store(true, Ordering::Release);
            return;
        }
        let exited = match child.lock().unwrap().as_mut() {
            Some(c) => c.try_wait().map(|s| s.is_some()).unwrap_or(true),
            // Déjà arrêté par OSTranslator (fermeture).
            None => return,
        };
        if exited {
            let log = log_path()
                .and_then(|p| std::fs::read_to_string(p).ok())
                .unwrap_or_default();
            let hint = log_path()
                .map(|p| format!(" (journal : {})", p.display()))
                .unwrap_or_default();
            let msg = if log.contains("Download failed") || log.contains("Cannot update models") {
                format!(
                    "LibreTranslate n'a pas pu télécharger les modèles de langue : une connexion \
                     internet est nécessaire au premier lancement{hint}"
                )
            } else {
                format!("le serveur LibreTranslate s'est arrêté{hint}")
            };
            state.fail(msg);
            return;
        }
        if started.elapsed() > timeout {
            state.fail(format!(
                "LibreTranslate n'a pas répondu en {} s (translate.server_timeout_s)",
                timeout.as_secs()
            ));
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

impl LocalServer {
    /// Attend que le serveur réponde (utilisé par `--once` et `--image`).
    pub fn wait_ready(&self, timeout: Duration) -> Result<()> {
        let started = Instant::now();
        let mut announced = false;
        loop {
            if self.state.ready() {
                return Ok(());
            }
            if let Some(f) = self.state.failure() {
                bail!(f);
            }
            if started.elapsed() > timeout {
                bail!("LibreTranslate n'a pas répondu à temps");
            }
            if !announced {
                eprintln!("{NotReady}");
                announced = true;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

/// Installation guidée : environnement Python dédié + `pip install libretranslate`.
pub fn install() -> Result<()> {
    let dir = venv_dir().context("dossier de données introuvable")?;
    let python = find_python()?;
    println!("Python : {}", python.join(" "));
    // Environnement laissé à moitié créé par un essai raté (pip absent) : on repart de zéro.
    if let Some(py) = venv_bin("python") {
        let has_pip = Command::new(&py)
            .args(["-m", "pip", "--version"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !has_pip {
            println!("Environnement incomplet, recréation : {}", dir.display());
            std::fs::remove_dir_all(&dir)
                .with_context(|| format!("suppression de {}", dir.display()))?;
        }
    }
    if venv_bin("python").is_none() {
        println!("Création de l'environnement : {}", dir.display());
        let status = Command::new(&python[0])
            .args(&python[1..])
            .args(["-m", "venv"])
            .arg(&dir)
            .status()
            .context("création de l'environnement Python")?;
        if !status.success() {
            let _ = std::fs::remove_dir_all(&dir);
            bail!("échec de `python -m venv` ({status}){}", VENV_HINT);
        }
    }
    let py = venv_bin("python").context("environnement Python incomplet")?;
    println!("Installation de LibreTranslate (plusieurs centaines de Mo, quelques minutes)…");
    for args in [
        &["-m", "pip", "install", "--upgrade", "pip"][..],
        &["-m", "pip", "install", "--upgrade", "libretranslate"][..],
    ] {
        let status = Command::new(&py)
            .args(args)
            .status()
            .context("lancement de pip")?;
        if !status.success() {
            bail!("échec de `pip {}` ({status})", args[2..].join(" "));
        }
    }
    println!(
        "LibreTranslate est installé. Il sera lancé et arrêté automatiquement avec OSTranslator \
         (translate.engine = \"libretranslate\"). Le premier lancement télécharge les modèles \
         des langues choisies."
    );
    Ok(())
}

/// Un Python 3.8 à 3.13 (versions prises en charge par LibreTranslate).
fn find_python() -> Result<Vec<String>> {
    let candidates: &[&[&str]] = if cfg!(windows) {
        &[
            &["py", "-3.13"],
            &["py", "-3.12"],
            &["py", "-3.11"],
            &["py", "-3.10"],
            &["python"],
            &["python3"],
        ]
    } else {
        &[
            &["python3.13"],
            &["python3.12"],
            &["python3.11"],
            &["python3.10"],
            &["python3"],
            &["python"],
        ]
    };
    for c in candidates {
        let out = Command::new(c[0])
            .args(&c[1..])
            .args([
                "-c",
                "import sys, venv; print(sys.version_info[0], sys.version_info[1])",
            ])
            .output();
        let Ok(out) = out else { continue };
        if !out.status.success() {
            continue;
        }
        let v = String::from_utf8_lossy(&out.stdout);
        let mut it = v.split_whitespace().filter_map(|n| n.parse::<u32>().ok());
        if let (Some(3), Some(minor)) = (it.next(), it.next())
            && (8..=13).contains(&minor)
        {
            return Ok(c.iter().map(|s| s.to_string()).collect());
        }
    }
    bail!("aucun Python 3.8 à 3.13 utilisable pour créer un environnement.{VENV_HINT}")
}

#[cfg(windows)]
const VENV_HINT: &str = " Installe Python 3.12 depuis python.org, puis relance.";
#[cfg(not(windows))]
const VENV_HINT: &str = " Sous Debian/Ubuntu : `sudo apt install python3-venv` \
     (ou python3.12-venv selon ta version), puis relance.";

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> TranslateConfig {
        TranslateConfig {
            engine: Engine::Libretranslate,
            ..Default::default()
        }
    }

    #[test]
    fn local_url_only_for_local_libretranslate() {
        let c = cfg();
        assert_eq!(local_url(&c).as_deref(), Some("http://127.0.0.1:5000"));
        let mut c2 = cfg();
        c2.url = Some("https://libretranslate.example.org".into());
        assert_eq!(local_url(&c2), None);
        let mut c3 = cfg();
        c3.url = Some("http://localhost:5100/".into());
        assert_eq!(local_url(&c3).as_deref(), Some("http://localhost:5100"));
        assert_eq!(port_of("http://localhost:5100", 5000), 5100);
        let mut c4 = cfg();
        c4.local_server = false;
        assert_eq!(local_url(&c4), None);
        let mut c5 = cfg();
        c5.engine = Engine::Deepl;
        assert_eq!(local_url(&c5), None);
    }

    #[test]
    fn loads_only_needed_languages() {
        let mut c = cfg();
        c.source_lang = "ja".into();
        c.target_lang = "fr".into();
        assert_eq!(server_languages(&c), "ja,fr");
        c.source_lang = "auto".into();
        assert_eq!(server_languages(&c), "en,fr");
        c.server_languages = Some("en, ja, fr".into());
        assert_eq!(server_languages(&c), "en,ja,fr");
    }
}
