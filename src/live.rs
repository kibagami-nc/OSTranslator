//! Mode direct : capture continue (≈15 fps), suivi des traductions quand le texte bouge,
//! et OCR des seules zones modifiées dans un thread séparé.
//!
//! ```text
//!  capture ──► Gray réduit ──► suivi des blocs (défilement) ──► overlay (immédiat)
//!                  │
//!                  └─► diff avec la dernière image lue ──► zones sales ──► thread OCR
//!                                                                     (Tesseract ×N + traduction)
//! ```
//!
//! L'OCR n'est relancé que lorsque l'écran s'est stabilisé (`settle_ms`), ou au plus tard
//! après `max_wait_ms` s'il bouge en continu. Pendant ce temps, les traductions déjà
//! affichées suivent le texte grâce à `vision::Template` (mode `exclude`). En mode `hide`,
//! les images capturées contiennent l'overlay lui-même : le texte sous les traductions est
//! invisible, et c'est le décalage de ce qui les entoure (`vision::estimate_shift`) qui
//! les fait suivre un défilement ou une fenêtre déplacée.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use image::RgbaImage;
use xcap::Monitor;

use crate::capture;
use crate::config::Config;
use crate::local_server::NotReady;
use crate::pipeline::{Processor, RenderBlock, Shared};
use crate::vision::{self, DiffGrid, Gray, Rect, RingMotion, Template, Track};

/// Au-delà de cette fraction de l'écran à relire, une seule passe complète est plus rapide.
const FULL_PASS_FRACTION: f64 = 0.5;
/// Durée pendant laquelle un bloc qui vient d'apparaître n'est pas jugé « dérangé ».
/// Mode hide : c'est aussi le temps pendant lequel l'ancienne place d'un bloc déplacé reste
/// masquée (l'overlay le redessine, en glissant, une image ou deux plus tard).
const SETTLING: Duration = Duration::from_millis(500);
/// Pause après une erreur d'OCR ou de traduction avant de réessayer.
const ERROR_BACKOFF: Duration = Duration::from_secs(3);
/// La zone traduite (loupe) doit rester immobile ce temps avant d'être adoptée.
const REGION_SETTLE: Duration = Duration::from_millis(250);
/// Mode hide : l'intervalle des relectures périodiques monte au plus à
/// `hide_refresh_ms` × ce facteur quand rien ne change.
const REFRESH_BACKOFF_MAX: u32 = 8;
/// Immobilité (sans relecture en attente) au-delà de laquelle la capture passe à `idle_fps`.
const IDLE_AFTER: Duration = Duration::from_secs(2);

pub struct LiveEngine {
    pub monitor_index: usize,
    pub processor: Processor,
    pub shared: Arc<Shared>,
    pub hide_mode: bool,
    pub config: Config,
    pub wake: Arc<dyn Fn() + Send + Sync>,
    /// Rejoue ces images au lieu de capturer l'écran, et écrit les blocs publiés sur stdout.
    pub replay: Option<Vec<PathBuf>>,
}

/// Source d'images.
/// - Windows : enregistreur DXGI de xcap (une image seulement quand l'écran change).
/// - Linux Wayland, quand la capture directe est refusée (GNOME) : flux du portail
///   ScreenCast via PipeWire. Le système demande une fois quel écran partager.
/// - Ailleurs, ou en cas d'échec : captures successives cadencées.
///
/// `Replay` rejoue des fichiers image (`--replay`), pour tester sans écran.
struct Source {
    kind: Kind,
    period: Duration,
    /// Période réduite quand l'écran est immobile (`capture.idle_fps`) ; jamais en rejeu.
    idle_period: Option<Duration>,
    /// Écran immobile : cadence `idle_period`.
    slow: bool,
    next_at: Instant,
}

fn period_for(fps: u32) -> Duration {
    Duration::from_secs_f64(1.0 / fps.clamp(1, 60) as f64)
}

enum Kind {
    Screen {
        monitor: Monitor,
        /// Taille physique de l'écran : les images du flux y sont ramenées.
        size: (u32, u32),
        recorder: Option<capture::FrameStream>,
    },
    Replay {
        files: Vec<PathBuf>,
        next: usize,
        current: Option<RgbaImage>,
    },
}

impl Source {
    fn open_screen(index: usize, fps: u32, idle_fps: u32) -> Result<Source> {
        let (monitor, info) = capture::select_monitor(Some(index))?;
        let recorder = capture::open_stream(&monitor, fps)?;
        Ok(Source {
            kind: Kind::Screen {
                monitor,
                size: (info.width, info.height),
                recorder,
            },
            period: period_for(fps),
            idle_period: (idle_fps > 0 && idle_fps < fps).then(|| period_for(idle_fps)),
            slow: false,
            next_at: Instant::now(),
        })
    }

    fn open_replay(files: Vec<PathBuf>, fps: u32) -> Source {
        Source {
            kind: Kind::Replay {
                files,
                next: 0,
                current: None,
            },
            period: period_for(fps),
            idle_period: None,
            slow: false,
            next_at: Instant::now(),
        }
    }

    fn current_period(&self) -> Duration {
        match self.idle_period {
            Some(p) if self.slow => p,
            _ => self.period,
        }
    }

    fn pace(&mut self) {
        let now = Instant::now();
        if self.next_at > now {
            std::thread::sleep(self.next_at - now);
        }
        self.next_at = (self.next_at + self.current_period()).max(Instant::now());
    }

    /// Image suivante, ou `None` si rien de neuf pendant une période.
    /// En rejeu, on ne passe au fichier suivant que lorsque le moteur est au repos (`idle`).
    fn next_frame(&mut self, idle: bool) -> Result<Option<(RgbaImage, Option<String>)>> {
        self.pace();
        let period = self.period;
        match &mut self.kind {
            Kind::Screen {
                monitor,
                size,
                recorder,
            } => {
                if let Some(stream) = recorder.as_ref() {
                    match stream.take(None, period) {
                        Ok(Some(frame)) => {
                            return capture::frame_to_image(frame, monitor, *size)
                                .map(|img| Some((img, None)));
                        }
                        Ok(None) => return Ok(None),
                        Err(()) => {
                            tracing::warn!(
                                "flux de capture arrêté, passage aux captures successives"
                            );
                            *recorder = None;
                        }
                    }
                }
                monitor
                    .capture_image()
                    .context("capture impossible")
                    .map(|img| Some((img, None)))
            }
            Kind::Replay {
                files,
                next,
                current,
            } => {
                if idle && *next < files.len() {
                    let path = &files[*next];
                    let img = image::open(path)
                        .with_context(|| format!("lecture de {}", path.display()))?
                        .to_rgba8();
                    *current = Some(img);
                    *next += 1;
                    let label = path.file_name().map(|n| n.to_string_lossy().into_owned());
                    return Ok(current.clone().map(|i| (i, label)));
                }
                Ok(current.clone().map(|i| (i, None)))
            }
        }
    }

    fn finished(&self) -> bool {
        matches!(&self.kind, Kind::Replay { files, next, .. } if *next >= files.len())
    }

    /// Image prise maintenant. Avec un flux, la première image arrivée après `after`
    /// (mode hide : une fois l'overlay effacé à l'écran).
    fn capture_now(&self, after: Instant) -> Result<RgbaImage> {
        match &self.kind {
            Kind::Screen {
                monitor,
                size,
                recorder: Some(stream),
            } => match stream.take(Some(after), Duration::from_millis(1000)) {
                Ok(Some(frame)) => capture::frame_to_image(frame, monitor, *size),
                Ok(None) => bail!("pas d'image du flux de capture après l'effacement de l'overlay"),
                Err(()) => bail!("le flux de capture s'est arrêté"),
            },
            Kind::Screen { monitor, .. } => monitor.capture_image().context("capture impossible"),
            Kind::Replay { current, .. } => current.clone().context("aucune image rejouée"),
        }
    }
}

/// Bloc affiché, avec de quoi le suivre.
struct Tracked {
    /// Bloc tel que lu par l'OCR (coordonnées au moment de la lecture).
    block: RenderBlock,
    template: Option<Template>,
    /// Décalage actuel depuis la lecture, en pixels physiques.
    offset: (i32, i32),
    /// Publication du bloc : pendant son apparition, l'overlay n'a pas encore fini de le
    /// dessiner et les captures (mode hide) changent à cause de lui.
    since: Instant,
    /// Ancienne traduction gardée à l'écran pendant que la suite de la relecture se
    /// traduit : remplacée (ou retirée) par le dernier envoi.
    stale: bool,
}

/// Zone que l'overlay peut couvrir pour un bloc : le fond dessiné peut déborder du bloc
/// quand la traduction est plus longue.
fn overlay_area(r: Rect) -> Rect {
    Rect::new(r.x - 8, r.y - 8, r.w + 16, r.h + r.h / 2 + 16)
}

impl Tracked {
    fn rect(&self) -> Rect {
        Rect::new(
            self.block.x as i32 + self.offset.0,
            self.block.y as i32 + self.offset.1,
            self.block.w.ceil() as i32,
            self.block.h.ceil() as i32,
        )
    }

    /// Bloc à afficher, en coordonnées de l'écran (`origin` : coin de la zone capturée).
    fn render(&self, origin: (i32, i32)) -> RenderBlock {
        let mut b = self.block.clone();
        b.x += (self.offset.0 + origin.0) as f32;
        b.y += (self.offset.1 + origin.1) as f32;
        b
    }
}

/// Une zone modifiée touche le pourtour du bloc et est au moins aussi grande que la
/// moitié du bloc (une petite animation voisine, un curseur clignotant, ne compte pas).
fn disturbed(block: &Rect, line_height: f32, regions: &[Rect]) -> bool {
    let margin = (line_height as i32).max(12);
    let ring = block.expand(margin, margin);
    regions
        .iter()
        .any(|r| r.intersects(&ring) && r.area() * 2 >= block.area())
}

/// Texte comparable : minuscules, lettres et chiffres seulement (l'OCR varie sur la
/// ponctuation et les espaces).
fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

struct Job {
    frame: Arc<RgbaImage>,
    gray: Gray,
    crops: Vec<Rect>,
}

/// Résultat d'une relecture. Une relecture peut arriver en deux fois : d'abord les blocs
/// dont la traduction était en cache (affichés sans attendre le réseau), puis les autres.
struct Done {
    gray: Arc<Gray>,
    crops: Vec<Rect>,
    result: Result<Vec<RenderBlock>>,
    elapsed: Duration,
    /// Premier envoi de la relecture : remplace les blocs des zones relues.
    replace: bool,
    /// Dernier envoi : le thread OCR est libre.
    last: bool,
}

fn spawn_ocr(
    mut processor: Processor,
    threads: usize,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> (Sender<Job>, Receiver<Done>) {
    let (job_tx, job_rx) = mpsc::channel::<Job>();
    let (done_tx, done_rx) = mpsc::channel::<Done>();
    std::thread::Builder::new()
        .name("ostranslator-ocr".into())
        .spawn(move || {
            for job in job_rx {
                let started = Instant::now();
                let gray = Arc::new(job.gray);
                let send = |result, replace, last| {
                    let ok = done_tx
                        .send(Done {
                            gray: gray.clone(),
                            crops: job.crops.clone(),
                            result,
                            elapsed: started.elapsed(),
                            replace,
                            last,
                        })
                        .is_ok();
                    wake();
                    ok
                };
                let blocks = match processor.recognize_regions(&job.frame, &job.crops, threads) {
                    Ok(b) => b,
                    Err(e) => {
                        if !send(Err(e), true, true) {
                            break;
                        }
                        continue;
                    }
                };
                let (ready, missing) = processor.split_cached(&job.frame, blocks);
                if missing.is_empty() {
                    if !send(Ok(ready), true, true) {
                        break;
                    }
                    continue;
                }
                // Les textes déjà connus s'affichent avant l'appel réseau pour les nouveaux.
                let replaced = !ready.is_empty();
                if replaced && !send(Ok(ready), true, false) {
                    break;
                }
                let rest = processor.translate_blocks(&job.frame, missing);
                if !send(rest, !replaced, true) {
                    break;
                }
            }
        })
        .expect("création du thread OCR");
    (job_tx, done_rx)
}

/// État de la boucle de capture.
struct Engine {
    monitor_index: usize,
    shared: Arc<Shared>,
    hide_mode: bool,
    cfg: Config,
    wake: Arc<dyn Fn() + Send + Sync>,
    tracked: Vec<Tracked>,
    next_id: u64,
    /// Dernière image lue par l'OCR (propre : sans l'overlay).
    reference: Option<Gray>,
    /// Mode hide : la même en couleurs, pour la décaler au pixel près quand l'écran défile.
    reference_img: Option<Arc<RgbaImage>>,
    /// Mode hide : places récentes des blocs déplacés (zone balayée), encore masquées le
    /// temps que l'overlay les redessine.
    trail: Vec<(Rect, Instant)>,
    /// Mode hide : défilement suivi depuis l'envoi de la dernière relecture (zone, décalage),
    /// pour placer ses blocs, lus avant, là où le texte se trouve maintenant.
    job_shift: Option<(Rect, (i32, i32))>,
    /// La zone traduite a changé pendant la relecture en cours : son résultat est jeté.
    discard_job: bool,
    prev: Option<Gray>,
    latest: Option<(Arc<RgbaImage>, Gray)>,
    last_motion: Instant,
    pending_since: Option<Instant>,
    last_clean: Instant,
    /// Mode hide : intervalle actuel des relectures périodiques. Il double à chaque
    /// relecture qui ne trouve rien de neuf (moins d'effacements de l'overlay) et revient
    /// à `hide_refresh_ms` au premier changement.
    refresh_every: Duration,
    /// La relecture en préparation vient de l'intervalle périodique.
    periodic: bool,
    busy: bool,
    retry_at: Option<Instant>,
    /// Des blocs viennent d'arriver de l'OCR : les recaler sur l'image courante.
    retrack: bool,
    replay: bool,
    /// Coin de la zone capturée (`capture.region`) sur l'écran.
    origin: (i32, i32),
    crop_rect: Option<Rect>,
    region_warned: bool,
    /// Zone demandée qui diffère de la zone actuelle, et depuis quand elle n'a pas bougé.
    region_seen: Option<Rect>,
    region_since: Instant,
    /// La loupe bouge : pas de relecture avant qu'elle s'arrête.
    region_moving: bool,
    /// Rejeu : fichier en cours, pour l'affichage.
    label: Option<String>,
}

impl LiveEngine {
    pub fn spawn(self) -> std::thread::JoinHandle<()> {
        std::thread::Builder::new()
            .name("ostranslator-live".into())
            .spawn(move || self.run())
            .expect("création du thread de capture")
    }

    fn run(self) {
        let threads = self.config.ocr.worker_threads();
        let (job_tx, done_rx) = spawn_ocr(self.processor, threads, self.wake.clone());
        let now = Instant::now();
        let refresh = Duration::from_millis(self.config.capture.hide_refresh_ms);
        let mut e = Engine {
            monitor_index: self.monitor_index,
            shared: self.shared,
            hide_mode: self.hide_mode,
            cfg: self.config,
            wake: self.wake,
            tracked: Vec::new(),
            next_id: 1,
            reference: None,
            reference_img: None,
            trail: Vec::new(),
            job_shift: None,
            discard_job: false,
            prev: None,
            latest: None,
            last_motion: now,
            pending_since: None,
            last_clean: now,
            refresh_every: refresh,
            periodic: false,
            busy: false,
            retry_at: None,
            retrack: false,
            replay: self.replay.is_some(),
            origin: (0, 0),
            crop_rect: None,
            region_warned: false,
            region_seen: None,
            region_since: now,
            region_moving: false,
            label: None,
        };
        let mut source: Option<Source> = self
            .replay
            .map(|files| Source::open_replay(files, e.cfg.capture.fps));
        let mut was_enabled = true;

        while !e.shared.quit.load(Ordering::Relaxed) {
            // Résultats OCR, même en pause (on les jette alors).
            loop {
                match done_rx.try_recv() {
                    Ok(done) => {
                        if done.last {
                            e.busy = false;
                        }
                        if e.discard_job {
                            // Coordonnées d'une ancienne zone : inutilisables.
                            e.discard_job = !done.last;
                            continue;
                        }
                        if e.shared.enabled.load(Ordering::Relaxed) {
                            e.apply(done);
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return,
                }
            }

            if !e.shared.enabled.load(Ordering::Relaxed) {
                if was_enabled {
                    source = None;
                    e.reset();
                    e.publish();
                    was_enabled = false;
                }
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            was_enabled = true;

            // Sélection de zone à la souris : l'écran est assombri, rien à lire.
            if e.shared.selecting.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }

            if source.is_none() {
                if capture::is_wayland() {
                    e.shared.set_status(
                        "Si le système demande quel écran partager, choisis l'écran entier",
                        false,
                    );
                    (e.wake)();
                }
                match Source::open_screen(
                    e.monitor_index,
                    e.cfg.capture.fps,
                    e.cfg.capture.idle_fps,
                ) {
                    Ok(s) => source = Some(s),
                    Err(err) => {
                        e.shared
                            .set_status(format!("Écran indisponible : {err:#}"), true);
                        (e.wake)();
                        std::thread::sleep(Duration::from_secs(2));
                        continue;
                    }
                }
            }
            let Some(src) = source.as_mut() else { continue };

            let idle = !e.busy && e.pending_since.is_none() && e.retry_at.is_none();
            if idle && src.finished() {
                e.shared.quit.store(true, Ordering::SeqCst);
                break;
            }
            // Écran immobile et rien à relire : cadence réduite jusqu'au prochain changement.
            let slow = idle && e.last_motion.elapsed() >= IDLE_AFTER;
            if slow != src.slow && src.idle_period.is_some() {
                tracing::debug!(
                    "capture : cadence {}",
                    if slow { "réduite" } else { "normale" }
                );
            }
            src.slow = slow;
            match src.next_frame(idle) {
                Ok(Some((img, label))) => {
                    if label.is_some() {
                        e.label = label;
                        e.print_replay("image");
                    }
                    e.on_frame(img)
                }
                Ok(None) => {}
                Err(err) => {
                    e.shared.set_status(format!("{err:#}"), true);
                    (e.wake)();
                    source = None;
                    std::thread::sleep(Duration::from_millis(500));
                    continue;
                }
            }

            if e.should_read()
                && let Some(job) = e.make_job(src)
            {
                e.busy = true;
                if job_tx.send(job).is_err() {
                    return;
                }
            }
        }
    }
}

impl Engine {
    fn reset(&mut self) {
        self.tracked.clear();
        self.reference = None;
        self.reference_img = None;
        self.trail.clear();
        self.prev = None;
        self.latest = None;
        self.pending_since = None;
        self.retry_at = None;
    }

    fn publish(&self) {
        self.publish_as("blocs");
    }

    fn publish_as(&self, event: &str) {
        tracing::debug!("publication ({event}) : {} bloc(s)", self.tracked.len());
        let blocks: Vec<RenderBlock> = self.tracked.iter().map(|t| t.render(self.origin)).collect();
        self.shared.state.lock().unwrap().blocks = blocks;
        (self.wake)();
        self.print_replay(event);
    }

    /// Rejeu : écrit l'état publié, pour vérifier le comportement sans écran.
    fn print_replay(&self, event: &str) {
        if !self.replay {
            return;
        }
        let label = self.label.as_deref().unwrap_or("-");
        println!("[{label}] {event} : {} bloc(s)", self.tracked.len());
        if event == "image" {
            return;
        }
        for t in &self.tracked {
            let b = t.render(self.origin);
            println!(
                "  #{} [{:.0},{:.0} {:.0}x{:.0}] {} → {}",
                b.id, b.x, b.y, b.w, b.h, b.source, b.text
            );
        }
    }

    /// Zones à ignorer dans les comparaisons : en mode `hide`, tout ce que l'overlay dessine.
    /// Les blocs publiés y sont ajoutés : l'overlay ne les a peut-être pas encore dessinés.
    fn mask(&self) -> Vec<Rect> {
        if self.hide_mode {
            let drawn = self.shared.drawn.lock().unwrap().clone();
            drawn
                .iter()
                .map(|r| r.expand(6, 6).translate(-self.origin.0, -self.origin.1))
                .chain(self.tracked.iter().map(|t| overlay_area(t.rect())))
                .chain(self.trail.iter().map(|(r, _)| *r))
                .collect()
        } else {
            Vec::new()
        }
    }

    /// Garde la zone traduite (`capture.region`, ou choisie à la souris) de l'image.
    /// Tout le moteur travaille ensuite dans les coordonnées de cette zone ;
    /// `origin` les ramène à l'écran.
    /// `None` : la zone est hors de l'écran capturé (loupe posée sur un autre écran),
    /// rien à lire.
    fn crop(&mut self, img: RgbaImage) -> Option<RgbaImage> {
        let (w, h) = img.dimensions();
        let full = Rect::new(0, 0, w as i32, h as i32);
        let region = *self.shared.region.lock().unwrap();
        let c = match region {
            Some(r) => Rect::new(r.x, r.y, r.w as i32, r.h as i32).clamp_to(w, h),
            None => full,
        };
        if c.w < 8 || c.h < 8 {
            if !self.region_warned {
                tracing::warn!("zone à traduire en dehors de l'écran ({w}x{h}) : rien à lire");
                self.shared.set_status(
                    "La loupe est hors de l'écran traduit : ramène-la sur l'écran principal",
                    true,
                );
                (self.wake)();
                self.region_warned = true;
                if !self.tracked.is_empty() {
                    self.tracked.clear();
                    self.publish();
                }
            }
            self.latest = None;
            self.prev = None;
            self.reference = None;
            self.reference_img = None;
            self.pending_since = None;
            self.discard_job = self.busy;
            self.crop_rect = None;
            return None;
        }
        if self.region_warned {
            self.region_warned = false;
            self.shared.clear_error();
            (self.wake)();
        }
        // Loupe en mouvement : on garde l'ancienne zone (et ses traductions, qui restent à
        // leur place à l'écran) jusqu'à ce que la nouvelle ne bouge plus.
        if let Some(old) = self.crop_rect
            && old != c
        {
            let now = Instant::now();
            if self.region_seen != Some(c) {
                self.region_seen = Some(c);
                self.region_since = now;
            }
            if now.duration_since(self.region_since) < REGION_SETTLE {
                self.region_moving = true;
                return Some(Self::cut(img, old, full));
            }
        }
        self.region_moving = false;
        if self.crop_rect != Some(c) {
            // Nouvelle zone (loupe déplacée ou agrandie) : les traductions restées dedans
            // sont toujours justes, l'écran dessous n'a pas bougé. On les garde, recalées
            // dans la nouvelle zone, et on relit tout.
            if let Some(old) = self.crop_rect {
                let (dx, dy) = (old.x - c.x, old.y - c.y);
                let inside = Rect::new(0, 0, c.w, c.h);
                for t in &mut self.tracked {
                    t.offset.0 += dx;
                    t.offset.1 += dy;
                }
                self.tracked.retain(|t| {
                    let r = t.rect();
                    r.x >= inside.x
                        && r.y >= inside.y
                        && r.x + r.w <= inside.x + inside.w
                        && r.y + r.h <= inside.y + inside.h
                });
                self.reference = None;
                self.reference_img = None;
                self.trail.clear();
                self.prev = None;
                self.job_shift = None;
                self.discard_job = self.busy;
                self.crop_rect = Some(c);
                self.origin = (c.x, c.y);
                self.publish();
            }
            self.crop_rect = Some(c);
            self.origin = (c.x, c.y);
        }
        Some(Self::cut(img, c, full))
    }

    fn cut(img: RgbaImage, c: Rect, full: Rect) -> RgbaImage {
        if c == full {
            return img;
        }
        image::imageops::crop_imm(&img, c.x as u32, c.y as u32, c.w as u32, c.h as u32).to_image()
    }

    fn on_frame(&mut self, img: RgbaImage) {
        let now = Instant::now();
        let Some(img) = self.crop(img) else { return };
        if self.unchanged(&img) {
            return;
        }
        let gray = Gray::from_rgba(&img, vision::factor_for(img.width()));
        self.trail.retain(|(_, at)| at.elapsed() < SETTLING);
        let mut mask = self.mask();

        let moved = match &self.prev {
            Some(p) => DiffGrid::compute(p, &gray, &mask)
                .is_none_or(|d| !self.significant(d.regions()).is_empty()),
            None => true,
        };
        if moved {
            self.reset_refresh();
            self.last_motion = now;
        }

        if (moved || self.retrack) && !self.hide_mode && !self.tracked.is_empty() {
            self.track(&gray);
        }
        if moved
            && self.hide_mode
            && !self.tracked.is_empty()
            && let Some(p) = self.prev.take()
        {
            let regions = DiffGrid::compute(&p, &gray, &mask)
                .map(|d| d.regions())
                .unwrap_or_default();
            if self.follow(&p, &gray, &img, &mask, &regions) {
                // Les blocs ont bougé : leurs nouvelles places (et les anciennes) sont masquées.
                mask = self.mask();
            } else {
                self.drop_disturbed(&regions);
            }
        }
        self.retrack = false;

        let differs = match &self.reference {
            Some(r) => DiffGrid::compute(r, &gray, &mask)
                .is_none_or(|d| !self.significant(d.regions()).is_empty()),
            None => true,
        };
        if differs {
            self.pending_since.get_or_insert(now);
        } else {
            self.pending_since = None;
        }

        self.prev = Some(gray.clone());
        self.latest = Some((Arc::new(img), gray));
    }

    /// Image identique à la précédente (écran immobile) : la comparaison des octets coûte
    /// bien moins que la conversion en gris. Seule la comparaison avec la référence est
    /// refaite (elle a pu changer, ou le masque) ; le reste donnerait le même résultat.
    fn unchanged(&mut self, img: &RgbaImage) -> bool {
        let (Some(prev), Some((last, _))) = (&self.prev, &self.latest) else {
            return false;
        };
        if self.retrack || prev.w == 0 || prev.h == 0 || **last != *img {
            return false;
        }
        let differs = match &self.reference {
            Some(r) => DiffGrid::compute(r, prev, &self.mask())
                .is_none_or(|d| !self.significant(d.regions()).is_empty()),
            None => true,
        };
        if differs {
            self.pending_since.get_or_insert(Instant::now());
        } else {
            self.pending_since = None;
        }
        true
    }

    fn reset_refresh(&mut self) {
        self.refresh_every = Duration::from_millis(self.cfg.capture.hide_refresh_ms);
    }

    /// Retire les anciennes traductions gardées pendant une relecture qui a échoué.
    fn drop_stale(&mut self) {
        let before = self.tracked.len();
        self.tracked.retain(|t| !t.stale);
        if self.tracked.len() != before {
            self.publish_as("anciens retirés");
        }
    }

    /// Mode hide : impossible de voir le texte sous une traduction, mais si tout ce qui
    /// l'entoure bouge (défilement, fenêtre déplacée), elle n'est plus à sa place.
    /// On la retire ; la relecture suivante la remettra au bon endroit.
    fn drop_disturbed(&mut self, regions: &[Rect]) {
        let before = self.tracked.len();
        self.tracked.retain(|t| {
            t.since.elapsed() < SETTLING || !disturbed(&t.rect(), t.block.line_height, regions)
        });
        if self.tracked.len() != before {
            self.publish_as("dérangés");
        }
    }

    /// Mode hide : suit un défilement ou une fenêtre déplacée sans voir le texte sous les
    /// traductions, d'après ce qui bouge autour d'elles (hors du masque). Les blocs proches
    /// de ce qui a changé sont décalés, ceux qui sortent de l'image retirés. `false` si
    /// aucun décalage cohérent n'est trouvé ou aucun bloc à déplacer (rien n'est modifié).
    fn follow(
        &mut self,
        prev: &Gray,
        gray: &Gray,
        img: &RgbaImage,
        mask: &[Rect],
        regions: &[Rect],
    ) -> bool {
        let Some((last, _)) = &self.latest else {
            return false;
        };
        let radius = self.cfg.capture.track_radius as i32;
        let Some(shift) = vision::estimate_shift((prev, last), (gray, img), mask, regions, radius)
        else {
            return false;
        };
        let (dx, dy) = (shift.dx, shift.dy);
        // Blocs à déplacer : ceux près de ce qui a changé, sauf si leur pourtour visible n'a
        // pas bougé. Un pourtour uni ou masqué ne dit rien : le bloc suit le mouvement global
        // (une erreur se corrige à la relecture suivante, la zone ayant changé).
        let Some(changed) = regions
            .iter()
            .chain(&shift.patches)
            .copied()
            .reduce(|a, b| a.union(&b))
        else {
            return false;
        };
        let check = vision::RingCheck::new(prev, last, img, mask);
        let moving: Vec<bool> = self
            .tracked
            .iter()
            .map(|t| {
                let margin = (t.block.line_height as i32).max(12);
                let r = t.rect();
                r.expand(margin, margin).intersects(&changed)
                    && check.motion(&r, margin, (dx, dy)) != RingMotion::Static
            })
            .collect();
        if !moving.iter().any(|m| *m) {
            return false;
        }
        // Zone qui défile : les zones modifiées où les vignettes se sont retrouvées ou qui
        // touchent un bloc déplacé, et les places balayées par ces blocs.
        let rings: Vec<Rect> = self
            .tracked
            .iter()
            .zip(&moving)
            .filter(|(_, m)| **m)
            .map(|(t, _)| {
                let margin = (t.block.line_height as i32).max(12);
                t.rect().expand(margin, margin)
            })
            .collect();
        let mut zone = regions
            .iter()
            .filter(|r| {
                shift.patches.iter().any(|p| p.intersects(r))
                    || rings.iter().any(|g| g.intersects(r))
            })
            .copied()
            .reduce(|a, b| a.union(&b));
        let (w, h) = img.dimensions();
        let now = Instant::now();
        let mut kept = Vec::with_capacity(self.tracked.len());
        for (mut t, m) in self.tracked.drain(..).zip(moving) {
            if !m {
                kept.push(t);
                continue;
            }
            let old = t.rect();
            t.offset.0 += dx;
            t.offset.1 += dy;
            let new = t.rect();
            // L'overlay glisse de l'ancienne place à la nouvelle : toute la zone balayée
            // peut contenir le bloc pendant quelques images.
            let area = overlay_area(old.union(&new));
            self.trail.push((area, now));
            zone = Some(zone.map_or(area, |z| z.union(&area)));
            if new.x >= 0 && new.y >= 0 && new.right() <= w as i32 && new.bottom() <= h as i32 {
                kept.push(t);
            }
        }
        self.tracked = kept;
        tracing::debug!("défilement suivi ({dx}, {dy})");
        if let Some(zone) = zone {
            self.shift_reference(zone, dx, dy);
            if self.busy {
                self.job_shift = Some(match self.job_shift {
                    Some((z, (sx, sy))) => (z.union(&zone), (sx + dx, sy + dy)),
                    None => (zone, (dx, dy)),
                });
            }
        }
        self.publish_as("suivi");
        true
    }

    /// Décale la référence comme l'écran dans la zone qui défile : le texte déjà lu qui a
    /// seulement bougé n'est pas relu, seule la bande découverte (marquée inconnue) l'est.
    fn shift_reference(&mut self, zone: Rect, dx: i32, dy: i32) {
        let (Some(img), Some(gray)) = (self.reference_img.as_mut(), &self.reference) else {
            return;
        };
        if img.dimensions() != gray.src {
            return;
        }
        let f = gray.f;
        let img = Arc::make_mut(img);
        let unknown = vision::shift_within(img, zone, dx, dy);
        let mut g = Gray::from_rgba(img, f);
        for r in &unknown {
            g.mark_unknown(r);
        }
        self.reference = Some(g);
    }

    /// Zones modifiées assez grandes pour compter : un curseur qui clignote, une icône
    /// animée ou un compteur ne relancent pas l'OCR. La référence n'est pas avancée pour
    /// autant : des petits changements qui s'accumulent (frappe) finissent par compter.
    fn significant(&self, regions: Vec<Rect>) -> Vec<Rect> {
        let min = self.cfg.capture.min_change_px as i32;
        regions
            .into_iter()
            .filter(|r| r.w > min || r.h > min)
            .collect()
    }

    /// Recale chaque bloc sur sa nouvelle position ; retire ceux dont le texte a disparu.
    fn track(&mut self, gray: &Gray) {
        let radius = self.cfg.capture.track_radius as i32;
        let mut hint: Option<(i32, i32)> = None;
        let mut changed = false;
        // Les plus grands blocs d'abord : leur décalage sert d'indice aux suivants.
        let mut order: Vec<usize> = (0..self.tracked.len()).collect();
        order.sort_by_key(|&i| {
            std::cmp::Reverse((self.tracked[i].block.w * self.tracked[i].block.h) as i64)
        });
        let mut lost = vec![false; self.tracked.len()];
        for i in order {
            let t = &mut self.tracked[i];
            let Some(tpl) = &t.template else { continue };
            match tpl.track(gray, t.offset, hint, radius) {
                Track::At(dx, dy) => {
                    if (dx, dy) != t.offset {
                        t.offset = (dx, dy);
                        hint = Some((dx, dy));
                        changed = true;
                    }
                }
                Track::Lost => {
                    lost[i] = true;
                    changed = true;
                }
            }
        }
        if changed {
            let mut i = 0;
            self.tracked.retain(|_| {
                let keep = !lost[i];
                i += 1;
                keep
            });
            self.publish_as("suivi");
        }
    }

    fn should_read(&mut self) -> bool {
        let now = Instant::now();
        if self.busy || self.latest.is_none() || self.region_moving {
            return false;
        }
        if self.retry_at.is_some_and(|t| now < t) {
            return false;
        }
        // Mode hide : relecture périodique de ce qui est caché sous les traductions.
        if self.hide_mode
            && self.cfg.capture.hide_refresh_ms > 0
            && !self.tracked.is_empty()
            && now.duration_since(self.last_clean) >= self.refresh_every
            && self.pending_since.is_none()
        {
            self.periodic = true;
            self.pending_since = Some(now - Duration::from_millis(self.cfg.capture.max_wait_ms));
        }
        let Some(since) = self.pending_since else {
            return false;
        };
        let settled = now.duration_since(self.last_motion)
            >= Duration::from_millis(self.cfg.capture.settle_ms);
        let overdue =
            now.duration_since(since) >= Duration::from_millis(self.cfg.capture.max_wait_ms);
        settled || overdue
    }

    /// Image propre (mode hide : overlay effacé le temps de la capture).
    fn clean_frame(&mut self, src: &Source) -> Option<(Arc<RgbaImage>, Gray)> {
        if !self.hide_mode {
            return self.latest.clone();
        }
        let must_hide = !self.shared.drawn.lock().unwrap().is_empty();
        if !must_hide && let Some(latest) = &self.latest {
            // Rien à l'écran : la dernière image est déjà propre.
            self.last_clean = Instant::now();
            return Some(latest.clone());
        }
        let hide_delay = Duration::from_millis(self.cfg.capture.hide_delay_ms);
        let hidden_at = Instant::now();
        self.shared
            .hidden_for_capture
            .store(true, Ordering::Release);
        (self.wake)();
        std::thread::sleep(hide_delay);
        // Une image du flux arrivée avant que l'effacement soit affiché contiendrait encore
        // les traductions : on exige une image postérieure à la moitié du délai.
        let captured = src.capture_now(hidden_at + hide_delay / 2);
        self.shared
            .hidden_for_capture
            .store(false, Ordering::Release);
        (self.wake)();
        self.last_clean = Instant::now();
        match captured {
            Ok(img) => {
                let img = self.crop(img)?;
                let gray = Gray::from_rgba(&img, vision::factor_for(img.width()));
                Some((Arc::new(img), gray))
            }
            Err(e) => {
                self.shared.set_status(format!("{e:#}"), true);
                None
            }
        }
    }

    fn make_job(&mut self, src: &Source) -> Option<Job> {
        self.pending_since = None;
        self.job_shift = None;
        let periodic = std::mem::take(&mut self.periodic);
        let (frame, gray) = self.clean_frame(src)?;
        let (w, h) = frame.dimensions();
        let full = Rect::new(0, 0, w as i32, h as i32);
        let crops = match &self.reference {
            Some(r) if r.same_geometry(&gray) && r.src == gray.src => {
                let grid = DiffGrid::compute(r, &gray, &[])?;
                let regions = self.significant(grid.regions());
                if regions.is_empty() {
                    if periodic {
                        // Rien de neuf sous les traductions : on espace les effacements.
                        let max = Duration::from_millis(self.cfg.capture.hide_refresh_ms)
                            * REFRESH_BACKOFF_MAX;
                        self.refresh_every = (self.refresh_every * 2).min(max);
                        tracing::debug!(
                            "relecture périodique sans changement, prochaine dans {:?}",
                            self.refresh_every
                        );
                    }
                    return None;
                }
                self.reset_refresh();
                let blocks: Vec<Rect> = self.tracked.iter().map(Tracked::rect).collect();
                let crops = vision::plan_crops(&regions, &blocks, w, h);
                let area: i64 = crops.iter().map(Rect::area).sum();
                if area as f64 > full.area() as f64 * FULL_PASS_FRACTION {
                    vec![full]
                } else {
                    crops
                }
            }
            _ => vec![full],
        };
        self.reference_img = self.hide_mode.then(|| frame.clone());
        if crops.is_empty() {
            self.reference = Some(gray);
            return None;
        }
        // La référence avance dès l'envoi : les changements pendant l'OCR relanceront une passe.
        self.reference = Some(gray.clone());
        tracing::debug!("OCR de {} zone(s) : {:?}", crops.len(), crops);
        Some(Job { frame, gray, crops })
    }

    fn apply(&mut self, done: Done) {
        let blocks = match done.result {
            Ok(b) => b,
            Err(e) if e.downcast_ref::<NotReady>().is_some() => {
                self.drop_stale();
                // Serveur de traduction local en cours de démarrage : message neutre,
                // nouvel essai dans une seconde.
                self.shared.set_status(e.to_string(), false);
                self.reference = None;
                self.reference_img = None;
                self.retry_at = Some(Instant::now() + Duration::from_secs(1));
                (self.wake)();
                return;
            }
            Err(e) => {
                tracing::warn!("{e:#}");
                self.drop_stale();
                self.shared.set_status(format!("{e:#}"), true);
                if self.replay {
                    // Rejeu : pas de nouvel essai, l'erreur est rendue par `--replay`.
                    self.shared.quit.store(true, Ordering::SeqCst);
                }
                // On relira ces zones plus tard.
                self.reference = None;
                self.reference_img = None;
                self.retry_at = Some(Instant::now() + ERROR_BACKOFF);
                (self.wake)();
                return;
            }
        };
        self.retry_at = None;
        self.shared.clear_error();
        tracing::debug!("{} bloc(s) en {:?}", blocks.len(), done.elapsed);

        // Mode hide : l'écran a défilé pendant la relecture, ses zones et ses blocs sont
        // ramenés là où le texte se trouve maintenant.
        let job_shift = self.job_shift;
        let drift = |r: &Rect| match job_shift {
            Some((zone, d)) if zone.intersects(r) => d,
            _ => (0, 0),
        };
        let (w, h) = done.gray.src;
        let full = Rect::new(0, 0, w as i32, h as i32);
        let crops: Vec<Rect> = done
            .crops
            .iter()
            .map(|c| {
                let (dx, dy) = drift(c);
                if *c == full { *c } else { c.translate(dx, dy) }
            })
            .collect();
        let mut removed = Vec::new();
        let mut kept = Vec::new();
        for t in self.tracked.drain(..) {
            // Second envoi : les anciennes traductions gardées en attendant cèdent la place.
            let stale = !done.replace && t.stale;
            if stale || done.replace && crops.iter().any(|c| c.intersects(&t.rect())) {
                removed.push(t);
            } else {
                kept.push(t);
            }
        }
        self.tracked = kept;

        // Garde-fou : si une image « propre » contenait encore l'overlay, l'OCR relit nos
        // propres traductions. On ne les retraduit jamais. Une traduction qui contient
        // encore son texte d'origine (nom propre, mot non traduit) ne compte pas : relire
        // l'original serait confondu avec elle.
        let ours: Vec<String> = self
            .tracked
            .iter()
            .chain(&removed)
            .filter_map(|t| {
                let text = normalize(&t.block.text);
                let source = normalize(&t.block.source);
                (!text.contains(&source)).then_some(text)
            })
            .collect();
        for mut b in blocks {
            let n = normalize(&b.source);
            if !n.is_empty()
                && ours
                    .iter()
                    .any(|o| *o == n || (n.len() > 12 && o.contains(&n)))
            {
                tracing::debug!(
                    "bloc ignoré (traduction déjà affichée relue) : {}",
                    b.source
                );
                continue;
            }
            tracing::debug!(
                "bloc [{:.0},{:.0} {:.0}x{:.0}] {} → {}",
                b.x,
                b.y,
                b.w,
                b.h,
                b.source,
                b.text
            );
            let rect = Rect::new(b.x as i32, b.y as i32, b.w.ceil() as i32, b.h.ceil() as i32);
            let offset = drift(&rect);
            let now = rect.translate(offset.0, offset.1);
            // Même texte au même endroit qu'avant : on garde l'identifiant (pas de clignotement).
            let reuse = removed.iter().position(|old| {
                let o = old.rect();
                old.block.source == b.source
                    && (o.x - now.x).abs() <= o.h.max(now.h) * 2
                    && (o.y - now.y).abs() <= o.h.max(now.h) * 2
            });
            b.id = match reuse {
                Some(i) => removed.swap_remove(i).block.id,
                None => {
                    self.next_id += 1;
                    self.next_id
                }
            };
            let template = Template::capture(&done.gray, &rect);
            self.tracked.push(Tracked {
                block: b,
                template,
                offset,
                since: Instant::now(),
                stale: false,
            });
        }
        if done.replace && !done.last {
            // Premier envoi (textes en cache) : le reste se traduit encore. Les anciennes
            // traductions qui ne gênent aucun nouveau bloc restent affichées jusque-là,
            // au lieu de laisser des trous pendant l'appel réseau.
            let fresh: Vec<Rect> = self.tracked.iter().map(Tracked::rect).collect();
            for mut old in removed {
                let r = old.rect();
                if !fresh.iter().any(|f| f.intersects(&r)) {
                    old.stale = true;
                    self.tracked.push(old);
                }
            }
        }
        self.retrack = true;
        let zones: Vec<String> = done
            .crops
            .iter()
            .map(|c| format!("{},{} {}x{}", c.x, c.y, c.w, c.h))
            .collect();
        let kind = match (done.replace, done.last) {
            (true, true) => "ocr",
            (true, false) => "ocr, en cache",
            (false, _) => "ocr, traduits",
        };
        self.publish_as(&format!(
            "{kind} [{}] en {:?}",
            zones.join(" | "),
            done.elapsed
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_ignores_case_spaces_and_punctuation() {
        assert_eq!(
            normalize("Les paramètres ont été enregistrés."),
            normalize("les  paramètres ont été enregistrés")
        );
        assert_ne!(normalize("Game Over"), normalize("Jeu terminé"));
    }

    #[test]
    fn small_nearby_change_does_not_disturb_a_block() {
        let block = Rect::new(100, 100, 400, 30);
        // Curseur clignotant juste à côté.
        assert!(!disturbed(&block, 30.0, &[Rect::new(510, 105, 24, 24)]));
        // Contenu loin du bloc.
        assert!(!disturbed(&block, 30.0, &[Rect::new(900, 600, 500, 200)]));
        // Défilement : tout le pourtour change.
        assert!(disturbed(&block, 30.0, &[Rect::new(80, 40, 600, 300)]));
    }
}
