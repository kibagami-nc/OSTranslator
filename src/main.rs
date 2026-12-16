// Pas de console qui s'ouvre avec l'overlay en build release sous Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod capture;
mod config;
mod disk_cache;
mod langdetect;
mod launcher;
mod live;
mod local_server;
mod loupe;
mod ocr;
mod overlay;
mod pipeline;
mod platform;
mod preprocess;
mod settings;
mod textfix;
mod translate;
mod tray;
mod vision;
#[cfg(target_os = "linux")]
mod wayland_stream;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::Parser;
use tracing_subscriber::EnvFilter;

use crate::config::{Config, Engine};
use crate::pipeline::{Processor, RenderBlock, Shared};

#[derive(Parser, Debug)]
#[command(
    version,
    about = "Traduit le texte affiché à l'écran via un overlay transparent"
)]
struct Cli {
    /// Fichier de configuration (défaut : dossier de config de l'OS)
    #[arg(short, long, value_name = "FICHIER")]
    config: Option<PathBuf>,

    /// Écrit une configuration exemple puis quitte
    #[arg(long)]
    init_config: bool,

    /// Installe LibreTranslate (traduction hors ligne) dans un environnement Python dédié
    #[arg(long)]
    install_libretranslate: bool,

    /// Liste les écrans détectés puis quitte
    #[arg(long)]
    list_monitors: bool,

    /// Ouvre la fenêtre de réglages
    #[arg(long)]
    settings: bool,

    /// Menu de choix des langues (processus enfant lancé avant l'overlay)
    #[arg(long, hide = true)]
    launcher: bool,

    /// Capture l'écran une fois, affiche les traductions dans le terminal et quitte
    #[arg(long)]
    once: bool,

    /// Traite une image au lieu de l'écran, puis quitte
    #[arg(long, value_name = "FICHIER")]
    image: Option<PathBuf>,

    /// Rejoue une suite d'images (fichiers ou dossier) dans le moteur du mode direct,
    /// sans overlay, et affiche chaque mise à jour des traductions
    #[arg(long, value_name = "FICHIER|DOSSIER", num_args = 1..)]
    replay: Vec<PathBuf>,

    /// Avec --replay : moteur en mode hide (les traductions ne sont pas exclues des
    /// captures ; le défilement est suivi d'après ce qui les entoure)
    #[arg(long, requires = "replay")]
    replay_hide: bool,

    /// Index de l'écran à traduire
    #[arg(short, long)]
    monitor: Option<usize>,

    /// Ne traduire qu'une zone de l'écran : X,Y,LARGEUR,HAUTEUR (pixels)
    #[arg(short, long, value_name = "X,Y,L,H")]
    region: Option<config::Region>,

    /// Moteur de traduction
    #[arg(short, long, value_enum)]
    engine: Option<Engine>,

    /// Langue source (ISO 639-1 ou "auto")
    #[arg(short, long)]
    source: Option<String>,

    /// Langue cible (ISO 639-1)
    #[arg(short, long)]
    target: Option<String>,
}

fn main() -> ExitCode {
    platform::init_process();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("ostranslator=info")),
        )
        .with_writer(std::io::stderr)
        .init();

    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            platform::report_fatal_error(&format!("{e:#}"));
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    if cli.init_config {
        let path = cli
            .config
            .clone()
            .or_else(config::default_path)
            .context("dossier de configuration introuvable, utilise --config")?;
        config::write_example(&path)?;
        println!("Configuration écrite : {}", path.display());
        return Ok(());
    }

    if cli.install_libretranslate {
        return local_server::install();
    }

    if cli.list_monitors {
        for m in capture::list_monitors()? {
            println!(
                "{}{} : {} — {}x{} à ({}, {}), échelle {}",
                m.index,
                if m.primary { "*" } else { "" },
                m.name,
                m.width,
                m.height,
                m.x,
                m.y,
                m.scale_factor
            );
        }
        return Ok(());
    }

    if cli.launcher {
        let path = cli
            .config
            .clone()
            .or_else(config::default_path)
            .context("dossier de configuration introuvable, utilise --config")?;
        let cfg = if path.exists() {
            config::load(Some(&path))?
        } else {
            Config::default()
        };
        return launcher::run(path, cfg);
    }

    if cli.settings {
        let path = cli
            .config
            .clone()
            .or_else(config::default_path)
            .context("dossier de configuration introuvable, utilise --config")?;
        // Fichier absent (même passé par --config) : réglages par défaut, créé à l'enregistrement.
        let cfg = if path.exists() {
            config::load(Some(&path))?
        } else {
            Config::default()
        };
        return settings::run(path, cfg);
    }

    let mut cfg = config::load(cli.config.as_deref())?;
    apply_overrides(&mut cfg, &cli);

    // Menu des langues avant l'overlay, sauf langues données en ligne de commande ou
    // relance après les réglages (OSTRANSLATOR_NO_LAUNCHER).
    let console = cli.image.is_some() || cli.once || !cli.replay.is_empty();
    if !console
        && cfg.translate.ask_at_start
        && cli.source.is_none()
        && cli.target.is_none()
        && std::env::var_os("OSTRANSLATOR_NO_LAUNCHER").is_none()
    {
        if !launcher::ask(cli.config.as_deref())? {
            return Ok(());
        }
        cfg = config::load(cli.config.as_deref())?;
        apply_overrides(&mut cfg, &cli);
    }

    // Fournisseur TLS pour les appels HTTPS. ring plutôt qu'aws-lc-rs : aucune dépendance
    // CMake/NASM à installer pour compiler sous Windows. Dépréciation liée au post-quantique
    // seulement, sans impact ici.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    // Mode console (--image, --once, --replay) : sans serveur, inutile d'aller plus loin.
    // Serveur LibreTranslate local : vit jusqu'à la fin de `run`, arrêté à sa destruction.
    // Si le lancement échoue en mode overlay, l'appli démarre quand même et affiche
    // l'erreur à chaque tentative de traduction.
    let (server, server_state) = match local_server::start(&cfg.translate) {
        Ok(s) => {
            let state = s.as_ref().map(|s| s.state.clone());
            (s, state)
        }
        Err(e) if !console => {
            tracing::warn!("{e:#}");
            (
                None,
                Some(local_server::ServerState::failed(format!("{e:#}"))),
            )
        }
        Err(e) => return Err(e),
    };
    if console && let Some(s) = &server {
        s.wait_ready(std::time::Duration::from_secs(
            cfg.translate.server_timeout_s,
        ))?;
    }
    let mut processor = build_processor(&cfg, server_state)?;

    if let Some(path) = &cli.image {
        let img = image::open(path)
            .with_context(|| format!("lecture de {}", path.display()))?
            .to_rgba8();
        print_blocks(&processor.process(&img)?);
        return Ok(());
    }

    if !cli.replay.is_empty() {
        return replay(cfg, processor, &cli.replay, cli.replay_hide);
    }

    let (monitor, info) = capture::select_monitor(cfg.capture.monitor)?;

    if cli.once {
        let img = capture::grab(&monitor)?;
        print_blocks(&processor.process(&img)?);
        return Ok(());
    }

    tray::set_config_path(cli.config.clone());
    let result = overlay::run(cfg, info, processor);
    // Arrête le serveur local avant une éventuelle relance (le port doit être libre).
    drop(server);
    if result.is_ok() && tray::restart_requested() {
        tray::relaunch()?;
    }
    result
}

fn replay(cfg: Config, processor: Processor, inputs: &[PathBuf], hide_mode: bool) -> Result<()> {
    let mut files = Vec::new();
    for p in inputs {
        if p.is_dir() {
            let mut entries: Vec<PathBuf> = std::fs::read_dir(p)
                .with_context(|| format!("lecture de {}", p.display()))?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                        matches!(e.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg")
                    })
                })
                .collect();
            entries.sort();
            files.extend(entries);
        } else {
            files.push(p.clone());
        }
    }
    anyhow::ensure!(!files.is_empty(), "aucune image à rejouer");
    let shared = Arc::new(Shared::new(true));
    *shared.region.lock().unwrap() = cfg.capture.region;
    let engine = live::LiveEngine {
        monitor_index: 0,
        processor,
        shared: shared.clone(),
        hide_mode,
        config: cfg,
        wake: Arc::new(|| {}),
        replay: Some(files),
    };
    engine
        .spawn()
        .join()
        .map_err(|_| anyhow::anyhow!("moteur interrompu"))?;
    if let Some(s) = shared
        .state
        .lock()
        .unwrap()
        .status
        .as_ref()
        .filter(|s| s.error)
    {
        anyhow::bail!("{}", s.text);
    }
    Ok(())
}

fn apply_overrides(cfg: &mut Config, cli: &Cli) {
    if let Some(e) = cli.engine {
        cfg.translate.engine = e;
    }
    if let Some(s) = &cli.source {
        cfg.translate.source_lang = s.clone();
    }
    if let Some(t) = &cli.target {
        cfg.translate.target_lang = t.clone();
    }
    if cli.region.is_some() {
        cfg.capture.region = cli.region;
    }
    if cli.monitor.is_some() {
        cfg.capture.monitor = cli.monitor;
    }
}

fn build_processor(
    cfg: &Config,
    server: Option<Arc<local_server::ServerState>>,
) -> Result<Processor> {
    let languages = cfg
        .ocr
        .languages
        .clone()
        .unwrap_or_else(|| translate::tesseract_lang(&cfg.translate.source_lang).to_string());
    let ocr = ocr::Tesseract::new(&cfg.ocr, languages);
    ocr.check()?;
    let engine = translate::build(&cfg.translate, server)?;
    Ok(Processor {
        ocr,
        translator: translate::CachedTranslator::for_config(engine, &cfg.translate),
        threads: cfg.ocr.worker_threads(),
    })
}

fn print_blocks(blocks: &[RenderBlock]) {
    if blocks.is_empty() {
        println!("(aucun texte détecté)");
    }
    for b in blocks {
        println!(
            "[{:.0},{:.0} {:.0}x{:.0}] {}\n    → {}",
            b.x, b.y, b.w, b.h, b.source, b.text
        );
    }
}
