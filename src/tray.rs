//! Icône dans la barre système : pause/reprise, choix de la zone, réglages, quitter.
//!
//! Linux : protocole StatusNotifierItem (D-Bus) via `ksni`. KDE, XFCE, Cinnamon, et GNOME
//! avec l'extension AppIndicator (installée par défaut sur Ubuntu) l'affichent.
//! Windows : `tray-icon`, créée sur le fil de la boucle d'événements de l'overlay.
//!
//! « Réglages… » ouvre `ostranslator --settings` dans un processus séparé. Si l'utilisateur
//! a enregistré quelque chose, l'overlay redémarre à la fermeture de la fenêtre pour
//! appliquer la nouvelle configuration.

use std::io::BufRead;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result};
use eframe::egui;

use crate::pipeline::Shared;

/// Fichier de config passé par `--config`, transmis à la fenêtre de réglages.
static CONFIG_PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
/// Demande de redémarrage après un changement de réglages.
static RESTART: AtomicBool = AtomicBool::new(false);
/// Une seule fenêtre de réglages à la fois.
static SETTINGS_OPEN: AtomicBool = AtomicBool::new(false);

pub fn set_config_path(path: Option<PathBuf>) {
    let _ = CONFIG_PATH.set(path);
}

pub fn restart_requested() -> bool {
    RESTART.load(Ordering::SeqCst)
}

/// Relance OSTranslator avec les mêmes arguments (après la fermeture de l'overlay).
pub fn relaunch() -> Result<()> {
    let exe = std::env::current_exe().context("chemin de l'exécutable")?;
    Command::new(exe)
        .args(std::env::args_os().skip(1))
        // Les langues viennent d'être réglées : pas de menu de lancement.
        .env("OSTRANSLATOR_NO_LAUNCHER", "1")
        .spawn()
        .context("redémarrage d'OSTranslator")?;
    Ok(())
}

/// Actions communes aux deux plateformes.
#[derive(Clone)]
struct Actions {
    shared: Arc<Shared>,
    ctx: egui::Context,
}

impl Actions {
    fn toggle(&self) {
        let enabled = !self.shared.enabled.fetch_xor(true, Ordering::SeqCst);
        self.shared.set_status(
            if enabled {
                "Traduction activée"
            } else {
                "Traduction en pause"
            },
            false,
        );
        self.ctx.request_repaint();
    }

    fn select_region(&self) {
        self.shared.selecting.store(true, Ordering::SeqCst);
        self.ctx.request_repaint();
    }

    fn quit(&self) {
        self.shared.quit.store(true, Ordering::SeqCst);
        self.ctx.request_repaint();
    }

    fn open_settings(&self) {
        if SETTINGS_OPEN.swap(true, Ordering::SeqCst) {
            return;
        }
        let this = self.clone();
        std::thread::spawn(move || {
            let saved = match run_settings_process() {
                Ok(saved) => saved,
                Err(e) => {
                    tracing::warn!("{e:#}");
                    this.shared
                        .set_status(format!("Réglages indisponibles : {e:#}"), true);
                    this.ctx.request_repaint();
                    false
                }
            };
            SETTINGS_OPEN.store(false, Ordering::SeqCst);
            if saved && !this.shared.quit.load(Ordering::SeqCst) {
                tracing::info!("réglages modifiés, redémarrage de l'overlay");
                RESTART.store(true, Ordering::SeqCst);
                this.quit();
            }
        });
    }
}

/// Lance la fenêtre de réglages et attend sa fermeture. Renvoie `true` si elle a enregistré.
fn run_settings_process() -> Result<bool> {
    let exe = std::env::current_exe().context("chemin de l'exécutable")?;
    let mut cmd = Command::new(exe);
    cmd.arg("--settings")
        .env("OSTRANSLATOR_SETTINGS_NOTIFY", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped());
    if let Some(Some(path)) = CONFIG_PATH.get() {
        cmd.arg("--config").arg(path);
    }
    let mut child = cmd.spawn().context("ouverture des réglages")?;
    let mut saved = false;
    if let Some(out) = child.stdout.take() {
        for line in std::io::BufReader::new(out).lines() {
            match line {
                Ok(l) if l.trim() == "saved" => saved = true,
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }
    let status = child.wait().context("fenêtre de réglages")?;
    if !status.success() && !saved {
        anyhow::bail!("la fenêtre de réglages s'est terminée en erreur ({status})");
    }
    Ok(saved)
}

/// Icône carrée RGBA (non prémultipliée) : bulle bleue, lignes de texte blanches et orange.
pub fn icon_rgba(size: u32) -> Vec<u8> {
    let s = size as f32;
    let mut px = vec![0u8; (size * size * 4) as usize];
    let radius = s * 0.22;
    let (x0, y0, x1, y1) = (s * 0.04, s * 0.04, s * 0.96, s * 0.80);
    let inside_rounded = |x: f32, y: f32| {
        if x < x0 || x > x1 || y < y0 || y > y1 {
            return false;
        }
        let cx = x.clamp(x0 + radius, x1 - radius);
        let cy = y.clamp(y0 + radius, y1 - radius);
        (x - cx).powi(2) + (y - cy).powi(2) <= radius * radius
    };
    // Pointe de la bulle, en bas à gauche.
    let inside_tail = |x: f32, y: f32| {
        let (tx, ty) = (s * 0.22, s * 0.96);
        y >= y1 - 1.0 && y <= ty && x >= tx - (ty - y) * 0.2 && x <= tx + (ty - y) * 0.9
    };
    let bar = |x: f32, y: f32, top: f32, len: f32| {
        let h = s * 0.11;
        x >= s * 0.20 && x <= s * (0.20 + len) && y >= s * top && y <= s * top + h
    };
    for j in 0..size {
        for i in 0..size {
            // Suréchantillonnage 4x4 pour des bords lisses.
            let mut acc = [0f32; 4];
            for sj in 0..4 {
                for si in 0..4 {
                    let x = i as f32 + (si as f32 + 0.5) / 4.0;
                    let y = j as f32 + (sj as f32 + 0.5) / 4.0;
                    let c: [f32; 4] = if !(inside_rounded(x, y) || inside_tail(x, y)) {
                        [0.0; 4]
                    } else if bar(x, y, 0.18, 0.60) || bar(x, y, 0.36, 0.42) {
                        [255.0, 255.0, 255.0, 255.0]
                    } else if bar(x, y, 0.54, 0.56) {
                        [255.0, 176.0, 64.0, 255.0]
                    } else {
                        [38.0, 99.0, 214.0, 255.0]
                    };
                    for k in 0..3 {
                        acc[k] += c[k] * c[3] / 255.0;
                    }
                    acc[3] += c[3];
                }
            }
            let o = ((j * size + i) * 4) as usize;
            let a = acc[3] / 16.0;
            if a > 0.0 {
                for k in 0..3 {
                    px[o + k] = (acc[k] / 16.0 * 255.0 / a).round().min(255.0) as u8;
                }
                px[o + 3] = a.round() as u8;
            }
        }
    }
    px
}

/// Icône de fenêtre (fenêtre de réglages).
pub fn window_icon() -> egui::IconData {
    egui::IconData {
        rgba: icon_rgba(64),
        width: 64,
        height: 64,
    }
}

pub use imp::Tray;

/// Crée l'icône. À appeler depuis le fil de la boucle d'événements de l'overlay.
pub fn spawn(shared: Arc<Shared>, ctx: egui::Context) -> Result<Tray> {
    imp::spawn(Actions { shared, ctx })
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use ksni::blocking::TrayMethods;
    use ksni::menu::{CheckmarkItem, StandardItem};
    use ksni::{Icon, MenuItem};

    struct SniTray {
        actions: Actions,
        /// Dernier état publié, pour rafraîchir le menu après un raccourci clavier.
        enabled: bool,
    }

    impl ksni::Tray for SniTray {
        fn id(&self) -> String {
            "ostranslator".into()
        }

        fn title(&self) -> String {
            "OSTranslator".into()
        }

        fn tool_tip(&self) -> ksni::ToolTip {
            ksni::ToolTip {
                title: "OSTranslator".into(),
                description: if self.enabled {
                    "Traduction active".into()
                } else {
                    "Traduction en pause".into()
                },
                ..Default::default()
            }
        }

        fn icon_pixmap(&self) -> Vec<Icon> {
            [22u32, 32, 48]
                .iter()
                .map(|&size| {
                    let mut data = icon_rgba(size);
                    // RGBA → ARGB (ordre réseau).
                    for p in data.as_chunks_mut::<4>().0 {
                        p.rotate_right(1);
                    }
                    Icon {
                        width: size as i32,
                        height: size as i32,
                        data,
                    }
                })
                .collect()
        }

        // Clic gauche : pause/reprise. Le menu reste au clic droit.
        fn activate(&mut self, _x: i32, _y: i32) {
            self.actions.toggle();
            self.enabled = self.actions.shared.enabled.load(Ordering::SeqCst);
        }

        fn menu(&self) -> Vec<MenuItem<Self>> {
            vec![
                CheckmarkItem {
                    label: "Traduction active".into(),
                    checked: self.enabled,
                    activate: Box::new(|t: &mut Self| {
                        t.actions.toggle();
                        t.enabled = t.actions.shared.enabled.load(Ordering::SeqCst);
                    }),
                    ..Default::default()
                }
                .into(),
                StandardItem {
                    label: "Choisir la zone à traduire".into(),
                    activate: Box::new(|t: &mut Self| t.actions.select_region()),
                    ..Default::default()
                }
                .into(),
                MenuItem::Separator,
                StandardItem {
                    label: "Réglages…".into(),
                    icon_name: "preferences-system".into(),
                    activate: Box::new(|t: &mut Self| t.actions.open_settings()),
                    ..Default::default()
                }
                .into(),
                StandardItem {
                    label: "Quitter".into(),
                    icon_name: "application-exit".into(),
                    activate: Box::new(|t: &mut Self| t.actions.quit()),
                    ..Default::default()
                }
                .into(),
            ]
        }
    }

    pub struct Tray {
        handle: ksni::blocking::Handle<SniTray>,
    }

    impl Drop for Tray {
        fn drop(&mut self) {
            let _ = self.handle.shutdown();
        }
    }

    pub(super) fn spawn(actions: Actions) -> Result<Tray> {
        let shared = actions.shared.clone();
        let enabled = shared.enabled.load(Ordering::SeqCst);
        let handle = SniTray { actions, enabled }
            .spawn()
            .context("aucune barre système compatible (StatusNotifierItem)")?;
        // Le menu est mis en cache par le bureau : on le republie quand l'état change
        // ailleurs (raccourci clavier).
        let watcher = handle.clone();
        std::thread::spawn(move || {
            while !shared.quit.load(Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(300));
                let now = shared.enabled.load(Ordering::SeqCst);
                let alive = watcher.update(|t| {
                    if t.enabled != now {
                        t.enabled = now;
                    }
                });
                if alive.is_none() {
                    break;
                }
            }
        });
        Ok(Tray { handle })
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{TrayIcon, TrayIconBuilder, TrayIconEvent};

    pub struct Tray {
        _icon: TrayIcon,
    }

    pub(super) fn spawn(actions: Actions) -> Result<Tray> {
        let toggle = MenuItem::new("Pause / reprise", true, None);
        let region = MenuItem::new("Choisir la zone à traduire", true, None);
        let settings = MenuItem::new("Réglages…", true, None);
        let quit = MenuItem::new("Quitter", true, None);
        let menu = Menu::new();
        menu.append_items(&[
            &toggle,
            &region,
            &PredefinedMenuItem::separator(),
            &settings,
            &quit,
        ])
        .context("menu de l'icône")?;

        let icon = tray_icon::Icon::from_rgba(icon_rgba(32), 32, 32).context("icône")?;
        let tray = TrayIconBuilder::new()
            .with_tooltip("OSTranslator")
            .with_icon(icon)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()
            .context("création de l'icône")?;

        let ids = (
            toggle.id().clone(),
            region.id().clone(),
            settings.id().clone(),
            quit.id().clone(),
        );
        let a = actions.clone();
        MenuEvent::set_event_handler(Some(Arc::new(move |ev: MenuEvent| {
            if ev.id == ids.0 {
                a.toggle();
            } else if ev.id == ids.1 {
                a.select_region();
            } else if ev.id == ids.2 {
                a.open_settings();
            } else if ev.id == ids.3 {
                a.quit();
            }
        })));
        // Clic gauche : pause/reprise.
        TrayIconEvent::set_event_handler(Some(move |ev: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: tray_icon::MouseButton::Left,
                button_state: tray_icon::MouseButtonState::Up,
                ..
            } = ev
            {
                actions.toggle();
            }
        }));
        Ok(Tray { _icon: tray })
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod imp {
    use super::*;

    pub struct Tray;

    pub(super) fn spawn(_actions: Actions) -> Result<Tray> {
        anyhow::bail!("icône de barre système non prise en charge sur ce système")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_has_opaque_center_and_transparent_corner() {
        let size = 32;
        let px = icon_rgba(size);
        assert_eq!(px.len(), (size * size * 4) as usize);
        assert_eq!(px[3], 0, "coin transparent");
        let c = ((size / 2 * size + 4) * 4) as usize;
        assert_eq!(px[c + 3], 255, "bulle opaque");
    }
}
