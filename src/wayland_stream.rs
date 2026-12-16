//! Flux de partage d'écran Wayland par le portail XDG ScreenCast, avec mémorisation
//! de l'autorisation.
//!
//! Sous GNOME Wayland, la capture directe est refusée : il faut passer par le portail,
//! qui demande quel écran partager. L'enregistreur de xcap ouvre une session sans
//! persistance, donc la question revient à chaque lancement. Ici on demande la
//! persistance « jusqu'à révocation explicite » et on garde le jeton de restauration
//! (`restore_token`) rendu par le portail : au lancement suivant, il est présenté au
//! portail, qui reprend le même écran sans rien demander.
//!
//! La partie PipeWire s'inspire de `xcap/src/linux/wayland_video_recorder.rs`
//! (xcap 0.10.1, licence Apache-2.0), avec en plus la prise en compte du stride, du
//! décalage des données et de formats supplémentaires (BGRA, BGR).

use std::io::Cursor;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use ashpd::desktop::{PersistMode, ResponseError, Session};
use pipewire::spa::param::ParamType;
use pipewire::spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use pipewire::spa::param::format_utils;
use pipewire::spa::param::video::{VideoFormat, VideoInfoRaw};
use pipewire::spa::pod::serialize::PodSerializer;
use pipewire::spa::pod::{self, Pod};
use pipewire::spa::utils::{Direction, Fraction, Rectangle, SpaTypes};
use pipewire::stream::{StreamFlags, StreamRc, StreamState};
use pipewire::{context::ContextRc, main_loop::MainLoopRc, properties};

/// Fichier du jeton de restauration du portail.
pub fn token_path() -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("ostranslator").join("screencast_token"))
}

/// Jeton enregistré, s'il existe et n'est pas vide.
pub fn load_token(path: &Path) -> Option<String> {
    let token = std::fs::read_to_string(path).ok()?;
    let token = token.trim();
    (!token.is_empty()).then(|| token.to_owned())
}

/// Enregistre le jeton (fichier lisible par l'utilisateur seul : il donne accès à
/// l'écran sans confirmation). Écriture dans un fichier temporaire puis renommage, pour
/// ne jamais laisser un jeton tronqué.
pub fn save_token(path: &Path, token: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(token.as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)
}

/// Oublie le jeton (refusé, expiré ou déjà consommé).
pub fn clear_token(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => tracing::warn!("suppression du jeton de partage d'écran impossible : {e}"),
    }
}

/// Disposition des pixels d'une image reçue de PipeWire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelLayout {
    Rgbx,
    Rgba,
    Bgrx,
    Bgra,
    Rgb,
    Bgr,
}

impl PixelLayout {
    fn from_video_format(format: VideoFormat) -> Option<PixelLayout> {
        Some(match format {
            VideoFormat::RGBx => PixelLayout::Rgbx,
            VideoFormat::RGBA => PixelLayout::Rgba,
            VideoFormat::BGRx => PixelLayout::Bgrx,
            VideoFormat::BGRA => PixelLayout::Bgra,
            VideoFormat::RGB => PixelLayout::Rgb,
            VideoFormat::BGR => PixelLayout::Bgr,
            _ => return None,
        })
    }

    fn bytes_per_pixel(self) -> usize {
        match self {
            PixelLayout::Rgb | PixelLayout::Bgr => 3,
            _ => 4,
        }
    }
}

/// Convertit une image en RGBA 8 bits compact. `stride` : octets par ligne dans `src`
/// (0 ou négatif : lignes jointives). `None` si les données sont trop courtes.
pub fn to_rgba(
    layout: PixelLayout,
    width: u32,
    height: u32,
    stride: i32,
    src: &[u8],
) -> Option<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    let bpp = layout.bytes_per_pixel();
    let row = w.checked_mul(bpp)?;
    let stride = match usize::try_from(stride) {
        Ok(s) if s > 0 => s,
        _ => row,
    };
    if stride < row || w == 0 || h == 0 {
        return None;
    }
    let needed = stride.checked_mul(h - 1)?.checked_add(row)?;
    if src.len() < needed {
        return None;
    }
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        let line = &src[y * stride..y * stride + row];
        match layout {
            PixelLayout::Rgba => out.extend_from_slice(line),
            PixelLayout::Rgbx => {
                for p in line.as_chunks::<4>().0 {
                    out.extend_from_slice(&[p[0], p[1], p[2], 255]);
                }
            }
            PixelLayout::Bgra => {
                for p in line.as_chunks::<4>().0 {
                    out.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
                }
            }
            PixelLayout::Bgrx => {
                for p in line.as_chunks::<4>().0 {
                    out.extend_from_slice(&[p[2], p[1], p[0], 255]);
                }
            }
            PixelLayout::Rgb => {
                for p in line.as_chunks::<3>().0 {
                    out.extend_from_slice(&[p[0], p[1], p[2], 255]);
                }
            }
            PixelLayout::Bgr => {
                for p in line.as_chunks::<3>().0 {
                    out.extend_from_slice(&[p[2], p[1], p[0], 255]);
                }
            }
        }
    }
    Some(out)
}

/// Session de partage d'écran ouverte : les images arrivent sur `frames`, `stop`
/// arrête le flux et ferme la session du portail.
pub struct PortalStream {
    pub frames: Receiver<xcap::Frame>,
    pub stop: Box<dyn FnOnce() + Send>,
}

/// Ouvre une session ScreenCast (écran entier, sans curseur si possible) et démarre la
/// lecture du flux PipeWire, au plus `fps` images par seconde.
pub fn open(fps: u32) -> Result<PortalStream> {
    let token_file = token_path();
    let token = token_file.as_deref().and_then(load_token);

    let (proxy, session, stream, fd) = pollster::block_on(async {
        let proxy = Screencast::new()
            .await
            .context("portail de partage d'écran injoignable")?;
        let (session, streams) = match start_session(&proxy, token.as_deref()).await {
            Ok(r) => {
                tracing::info!(
                    "{}",
                    if token.is_some() {
                        "partage d'écran : autorisation mémorisée présentée au portail"
                    } else {
                        "partage d'écran : première demande (le système demande quel écran)"
                    }
                );
                r
            }
            Err(StartError::Cancelled) => bail!("partage d'écran annulé"),
            Err(StartError::Other(e)) if token.is_some() => {
                // Jeton refusé ou expiré : on oublie l'autorisation et on redemande.
                tracing::info!(
                    "autorisation de partage d'écran non reprise ({e}), nouvelle demande"
                );
                if let Some(path) = &token_file {
                    clear_token(path);
                }
                match start_session(&proxy, None).await {
                    Ok(r) => r,
                    Err(StartError::Cancelled) => bail!("partage d'écran annulé"),
                    Err(StartError::Other(e)) => return Err(e),
                }
            }
            Err(StartError::Other(e)) => return Err(e),
        };

        if let Some(path) = &token_file {
            match streams.restore_token() {
                // Le jeton ne sert qu'une fois : le portail en rend un nouveau à chaque
                // session.
                Some(new) => {
                    if let Err(e) = save_token(path, new) {
                        tracing::warn!(
                            "enregistrement du jeton de partage d'écran impossible : {e}"
                        );
                    }
                }
                None => clear_token(path),
            }
        }

        let stream = streams
            .streams()
            .first()
            .cloned()
            .ok_or_else(|| anyhow!("aucun écran partagé"))?;
        // Accès PipeWire fourni par le portail (indispensable dans un bac à sable).
        let fd = match proxy
            .open_pipe_wire_remote(&session, Default::default())
            .await
        {
            Ok(fd) => Some(fd),
            Err(e) => {
                tracing::debug!("accès PipeWire du portail indisponible ({e}), connexion directe");
                None
            }
        };
        Ok((proxy, session, stream, fd))
    })?;

    let (frames_tx, frames) = mpsc::channel();
    let (quit_tx, quit_rx) = pipewire::channel::channel::<()>();
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
    let node = stream.pipe_wire_node_id();
    let interval = Duration::from_secs_f64(1.0 / fps.clamp(1, 60) as f64);
    let thread = std::thread::Builder::new()
        .name("ostranslator-pipewire".into())
        .spawn(move || {
            let ready = ready_tx.clone();
            if let Err(e) = run_pipewire(node, fd, interval, frames_tx, quit_rx, ready_tx) {
                let _ = ready.send(Err(e.to_string()));
            }
        })
        .context("thread PipeWire")?;

    let close = move || {
        let _ = pollster::block_on(session.close());
        drop(proxy);
    };
    match ready_rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            close();
            bail!("flux PipeWire : {e}");
        }
        Err(_) => {
            let _ = quit_tx.send(());
            close();
            bail!("flux PipeWire : pas de réponse");
        }
    }
    tracing::info!("partage d'écran Wayland démarré (nœud PipeWire {node})");
    let stop = Box::new(move || {
        let _ = quit_tx.send(());
        let _ = thread.join();
        close();
    });
    Ok(PortalStream { frames, stop })
}

enum StartError {
    Cancelled,
    Other(anyhow::Error),
}

impl From<ashpd::Error> for StartError {
    fn from(e: ashpd::Error) -> Self {
        match e {
            ashpd::Error::Response(ResponseError::Cancelled) => StartError::Cancelled,
            e => StartError::Other(e.into()),
        }
    }
}

/// Crée une session, choisit les sources (écran seulement, persistance demandée) et la
/// démarre. Sans jeton valable, c'est ici que le système affiche sa question.
async fn start_session(
    proxy: &Screencast,
    token: Option<&str>,
) -> std::result::Result<(Session<Screencast>, ashpd::desktop::screencast::Streams), StartError> {
    let session = proxy.create_session(Default::default()).await?;
    let result = async {
        let mut options = SelectSourcesOptions::default()
            .set_sources(SourceType::MONITOR)
            .set_multiple(false);
        // Curseur caché si le portail le permet (propriété apparue en version 2).
        if proxy.version() >= 2
            && proxy
                .available_cursor_modes()
                .await
                .is_ok_and(|m| m.contains(CursorMode::HIDDEN))
        {
            options = options.set_cursor_mode(CursorMode::HIDDEN);
        }
        // Persistance et jeton : version 4 du portail.
        if proxy.version() >= 4 {
            options = options
                .set_persist_mode(PersistMode::ExplicitlyRevoked)
                .set_restore_token(token);
        }
        proxy.select_sources(&session, options).await?.response()?;
        let streams = proxy
            .start(&session, None, Default::default())
            .await?
            .response()?;
        Ok::<_, ashpd::Error>(streams)
    }
    .await;
    match result {
        Ok(streams) => Ok((session, streams)),
        Err(e) => {
            let _ = session.close().await;
            Err(e.into())
        }
    }
}

/// Format négocié du flux.
#[derive(Default)]
struct StreamData {
    format: VideoInfoRaw,
    last_sent: Option<Instant>,
}

/// Boucle PipeWire : lit le flux du nœud `node` jusqu'à `quit_rx` ou fin du flux, et
/// envoie les images RGBA sur `frames`, au plus une par `interval`.
fn run_pipewire(
    node: u32,
    fd: Option<OwnedFd>,
    interval: Duration,
    frames: Sender<xcap::Frame>,
    quit_rx: pipewire::channel::Receiver<()>,
    ready: mpsc::SyncSender<Result<(), String>>,
) -> Result<()> {
    pipewire::init();
    let main_loop = MainLoopRc::new(None)?;
    let context = ContextRc::new(&main_loop, None)?;
    let core = match fd {
        Some(fd) => context.connect_fd_rc(fd, None)?,
        None => context.connect_rc(None)?,
    };
    let stream = StreamRc::new(
        core,
        "OSTranslator",
        properties::properties! {
            *pipewire::keys::MEDIA_TYPE => "Video",
            *pipewire::keys::MEDIA_CATEGORY => "Capture",
            *pipewire::keys::MEDIA_ROLE => "Screen",
        },
    )?;

    let loop_on_state = main_loop.clone();
    let _listener = stream
        .add_local_listener_with_user_data(StreamData::default())
        .state_changed(move |_, _, old, new| match new {
            StreamState::Error(e) => {
                tracing::warn!("flux de partage d'écran en erreur : {e}");
                loop_on_state.quit();
            }
            StreamState::Unconnected if old != StreamState::Unconnected => {
                tracing::info!("partage d'écran arrêté par le système");
                loop_on_state.quit();
            }
            _ => {}
        })
        .param_changed(|_, data, id, param| {
            let Some(param) = param else { return };
            if id != ParamType::Format.as_raw() {
                return;
            }
            match format_utils::parse_format(param) {
                Ok((MediaType::Video, MediaSubtype::Raw)) => {}
                _ => return,
            }
            if let Err(e) = data.format.parse(param) {
                tracing::warn!("format du flux illisible : {e:?}");
            }
        })
        .process(move |stream, data| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let now = Instant::now();
            if data.last_sent.is_some_and(|t| now - t < interval) {
                return;
            }
            let Some(layout) = PixelLayout::from_video_format(data.format.format()) else {
                tracing::warn!("format de pixels non géré : {:?}", data.format.format());
                return;
            };
            let size = data.format.size();
            let datas = buffer.datas_mut();
            let Some(d) = datas.first_mut() else { return };
            let (offset, len, stride) = {
                let c = d.chunk();
                (c.offset() as usize, c.size() as usize, c.stride())
            };
            let Some(bytes) = d.data() else { return };
            let start = offset.min(bytes.len());
            // Taille 0 : certains compositeurs ne la renseignent pas, on prend tout.
            let end = if len == 0 {
                bytes.len()
            } else {
                start.saturating_add(len).min(bytes.len())
            };
            if let Some(rgba) = to_rgba(layout, size.width, size.height, stride, &bytes[start..end])
            {
                data.last_sent = Some(now);
                let _ = frames.send(xcap::Frame::new(size.width, size.height, rgba));
            }
        })
        .register()?;

    let obj = pod::object!(
        SpaTypes::ObjectParamFormat,
        ParamType::EnumFormat,
        pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        pod::property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            // Première valeur : format préféré ; les suivantes : les choix possibles.
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
            VideoFormat::RGBx,
            VideoFormat::RGBA,
            VideoFormat::RGB,
            VideoFormat::BGR
        ),
        pod::property!(
            FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            Rectangle {
                width: 1920,
                height: 1080
            },
            Rectangle {
                width: 1,
                height: 1
            },
            Rectangle {
                width: 8192,
                height: 8192
            }
        ),
        pod::property!(
            FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            Fraction { num: 30, denom: 1 },
            Fraction { num: 0, denom: 1 },
            Fraction {
                num: 1000,
                denom: 1
            }
        ),
    );
    let values = PodSerializer::serialize(Cursor::new(Vec::new()), &pod::Value::Object(obj))
        .map_err(|e| anyhow!("description du format : {e:?}"))?
        .0
        .into_inner();
    let mut params = [Pod::from_bytes(&values).context("description du format")?];
    stream.connect(
        Direction::Input,
        Some(node),
        StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS,
        &mut params,
    )?;

    let loop_on_quit = main_loop.clone();
    let _quit = quit_rx.attach(main_loop.loop_(), move |()| loop_on_quit.quit());
    let _ = ready.send(Ok(()));
    main_loop.run();
    let _ = stream.disconnect();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_file(name: &str) -> PathBuf {
        std::env::temp_dir()
            .join(format!("ostranslator-test-{}-{name}", std::process::id()))
            .join("screencast_token")
    }

    #[test]
    fn token_round_trip_and_clear() {
        let path = temp_file("token");
        assert_eq!(load_token(&path), None);
        save_token(&path, "abc-123\n").unwrap();
        assert_eq!(load_token(&path).as_deref(), Some("abc-123"));
        save_token(&path, "nouveau").unwrap();
        assert_eq!(load_token(&path).as_deref(), Some("nouveau"));
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        clear_token(&path);
        assert_eq!(load_token(&path), None);
        clear_token(&path);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn empty_token_is_ignored() {
        let path = temp_file("vide");
        save_token(&path, "  \n").unwrap();
        assert_eq!(load_token(&path), None);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Image 2x2 avec 2 octets de remplissage en fin de ligne.
    fn padded(pixels: [[u8; 4]; 4], bpp: usize) -> (Vec<u8>, i32) {
        let stride = 2 * bpp + 2;
        let mut buf = Vec::new();
        for row in pixels.chunks(2) {
            for p in row {
                buf.extend_from_slice(&p[..bpp]);
            }
            buf.extend_from_slice(&[0xEE, 0xEE]);
        }
        (buf, stride as i32)
    }

    const PX: [[u8; 4]; 4] = [
        [1, 2, 3, 4],
        [5, 6, 7, 8],
        [9, 10, 11, 12],
        [13, 14, 15, 16],
    ];

    #[test]
    fn converts_four_byte_layouts_with_stride() {
        let (buf, stride) = padded(PX, 4);
        let rgba = to_rgba(PixelLayout::Rgba, 2, 2, stride, &buf).unwrap();
        assert_eq!(rgba, PX.concat());
        let rgbx = to_rgba(PixelLayout::Rgbx, 2, 2, stride, &buf).unwrap();
        assert_eq!(&rgbx[..8], &[1, 2, 3, 255, 5, 6, 7, 255]);
        let bgra = to_rgba(PixelLayout::Bgra, 2, 2, stride, &buf).unwrap();
        assert_eq!(&bgra[..8], &[3, 2, 1, 4, 7, 6, 5, 8]);
        let bgrx = to_rgba(PixelLayout::Bgrx, 2, 2, stride, &buf).unwrap();
        assert_eq!(&bgrx[8..], &[11, 10, 9, 255, 15, 14, 13, 255]);
    }

    #[test]
    fn converts_three_byte_layouts_with_stride() {
        let (buf, stride) = padded(PX, 3);
        let rgb = to_rgba(PixelLayout::Rgb, 2, 2, stride, &buf).unwrap();
        assert_eq!(
            rgb,
            [1, 2, 3, 255, 5, 6, 7, 255, 9, 10, 11, 255, 13, 14, 15, 255]
        );
        let bgr = to_rgba(PixelLayout::Bgr, 2, 2, stride, &buf).unwrap();
        assert_eq!(&bgr[..4], &[3, 2, 1, 255]);
    }

    #[test]
    fn packed_rows_when_stride_is_unknown() {
        let buf = PX.concat();
        assert_eq!(to_rgba(PixelLayout::Rgba, 2, 2, 0, &buf).unwrap(), buf);
        assert_eq!(to_rgba(PixelLayout::Rgba, 2, 2, -8, &buf).unwrap(), buf);
    }

    #[test]
    fn rejects_short_or_inconsistent_buffers() {
        let (buf, stride) = padded(PX, 4);
        assert_eq!(
            to_rgba(PixelLayout::Rgba, 2, 2, stride, &buf[..buf.len() - 3]),
            None
        );
        // Dernière ligne sans remplissage : acceptée.
        assert!(to_rgba(PixelLayout::Rgba, 2, 2, stride, &buf[..buf.len() - 2]).is_some());
        assert_eq!(to_rgba(PixelLayout::Rgba, 2, 2, 4, &buf), None);
        assert_eq!(to_rgba(PixelLayout::Rgba, 0, 2, 0, &buf), None);
    }
}
