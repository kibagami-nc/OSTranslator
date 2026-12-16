//! Fenêtre transparente, sans bordure, toujours au premier plan, qui laisse passer les clics.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use eframe::egui::{self, Color32, FontId, Pos2, Rect, Vec2};
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

use crate::capture::MonitorInfo;
use crate::config::{CaptureMode, Config, OverlayConfig, Region};
use crate::live::LiveEngine;
use crate::loupe::{self, InputRegion, Loupe};
use crate::pipeline::{Processor, RenderBlock, Shared, Worker};
use crate::platform;
use crate::vision;

const STATUS_SECS: f32 = 5.0;
const MIN_FONT: f32 = 8.0;
/// Constante de temps du glissement vers la nouvelle position (s).
const SLIDE_TAU: f32 = 0.045;
/// Durée d'un fondu entrant ou sortant (s).
const FADE_SECS: f32 = 0.12;
/// Au-delà de ce saut (pixels physiques), pas de glissement : on se place directement.
const SNAP_PX: f32 = 400.0;

/// Bloc à l'écran, avec sa position et son opacité animées.
struct Shown {
    block: RenderBlock,
    x: f32,
    y: f32,
    alpha: f32,
    present: bool,
}

pub struct OverlayApp {
    shared: Arc<Shared>,
    bg_alpha: u8,
    font_scale: f32,
    animate: bool,
    shown: HashMap<u64, Shown>,
    /// Mode direct : la zone traduite peut être choisie à la souris.
    live: bool,
    /// Sélection de zone : l'overlay capte-t-il la souris, et où le glisser a commencé.
    capturing_mouse: bool,
    drag_start: Option<Pos2>,
    /// Loupe (mode direct) : la fenêtre n'occupe que le cadre déplaçable.
    loupe: Option<Loupe>,
    _hotkeys: Option<GlobalHotKeyManager>,
    _tray: Option<crate::tray::Tray>,
}

impl OverlayApp {
    /// Fait avancer les animations de `dt` secondes. Renvoie `true` si elles continuent.
    fn step(&mut self, blocks: &[RenderBlock], dt: f32) -> bool {
        for s in self.shown.values_mut() {
            s.present = false;
        }
        for b in blocks {
            let s = self.shown.entry(b.id).or_insert_with(|| Shown {
                block: b.clone(),
                x: b.x,
                y: b.y,
                alpha: 0.0,
                present: true,
            });
            s.block = b.clone();
            s.present = true;
        }
        if !self.animate {
            self.shown.retain(|_, s| s.present);
            for s in self.shown.values_mut() {
                s.x = s.block.x;
                s.y = s.block.y;
                s.alpha = 1.0;
            }
            return false;
        }
        let k = 1.0 - (-dt / SLIDE_TAU).exp();
        let fade = dt / FADE_SECS;
        let mut busy = false;
        for s in self.shown.values_mut() {
            let (dx, dy) = (s.block.x - s.x, s.block.y - s.y);
            if dx.abs().max(dy.abs()) > SNAP_PX || dx.hypot(dy) < 0.5 {
                s.x = s.block.x;
                s.y = s.block.y;
            } else {
                s.x += dx * k;
                s.y += dy * k;
                busy = true;
            }
            let target = if s.present { 1.0 } else { 0.0 };
            if s.alpha != target {
                s.alpha = if s.alpha < target {
                    (s.alpha + fade).min(1.0)
                } else {
                    (s.alpha - fade).max(0.0)
                };
                busy = true;
            }
        }
        self.shown.retain(|_, s| s.present || s.alpha > 0.0);
        busy
    }
}

impl OverlayApp {
    /// Sélection de la zone à traduire : l'overlay capte la souris le temps d'un glisser.
    /// Un simple clic revient à tout l'écran ; clic droit ou le raccourci annule.
    fn region_selection(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        screen: Rect,
        ppp: f32,
    ) {
        let selecting = self.live && self.shared.selecting.load(Ordering::Acquire);
        if selecting != self.capturing_mouse {
            self.capturing_mouse = selecting;
            self.drag_start = None;
            ctx.send_viewport_cmd(egui::ViewportCommand::MousePassthrough(!selecting));
            if selecting {
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
        }
        if !selecting {
            return;
        }

        painter.rect_filled(screen, 0.0, Color32::from_black_alpha(110));
        let (pos, pressed, down, released, cancel) = ctx.input(|i| {
            (
                i.pointer.interact_pos(),
                i.pointer.primary_pressed(),
                i.pointer.primary_down(),
                i.pointer.primary_released(),
                i.pointer.secondary_pressed() || i.key_pressed(egui::Key::Escape),
            )
        });
        if cancel {
            self.finish_selection(None, false);
            return;
        }
        if pressed {
            self.drag_start = pos;
        }
        let rect = match (self.drag_start, pos) {
            (Some(a), Some(b)) => Some(Rect::from_two_pos(a, b)),
            _ => None,
        };
        if let Some(r) = rect.filter(|_| down || released) {
            painter.rect_filled(r, 0.0, Color32::from_white_alpha(18));
            painter.rect_stroke(
                r,
                0.0,
                egui::Stroke::new(2.0, Color32::from_rgb(80, 170, 255)),
                egui::StrokeKind::Outside,
            );
            let label = format!("{:.0} × {:.0}", r.width() * ppp, r.height() * ppp);
            painter.text(
                r.left_top() - Vec2::new(0.0, 6.0),
                egui::Align2::LEFT_BOTTOM,
                label,
                FontId::proportional(13.0),
                Color32::WHITE,
            );
        }
        if released {
            let chosen = rect.filter(|r| r.width() * ppp >= 16.0 && r.height() * ppp >= 16.0);
            let region = chosen.map(|r| Region {
                x: (r.min.x * ppp).round() as i32,
                y: (r.min.y * ppp).round() as i32,
                w: (r.width() * ppp).round() as u32,
                h: (r.height() * ppp).round() as u32,
            });
            self.finish_selection(region, true);
            return;
        }
        painter.text(
            screen.center(),
            egui::Align2::CENTER_CENTER,
            "Glisse pour choisir la zone à traduire\nClic simple : tout l'écran · Clic droit : annuler",
            FontId::proportional(20.0),
            Color32::WHITE,
        );
        ctx.request_repaint();
    }

    fn finish_selection(&mut self, region: Option<Region>, apply: bool) {
        self.drag_start = None;
        if apply {
            *self.shared.region.lock().unwrap() = region;
            self.shared.set_status(
                match region {
                    Some(r) => format!(
                        "Zone : {},{},{},{} (capture.region pour la garder)",
                        r.x, r.y, r.w, r.h
                    ),
                    None => "Zone : tout l'écran".to_string(),
                },
                false,
            );
        } else {
            self.shared.set_status("Sélection annulée", false);
        }
        self.shared.selecting.store(false, Ordering::Release);
    }
}

impl eframe::App for OverlayApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.shared.quit.load(Ordering::Relaxed) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let hidden = self.shared.hidden_for_capture.load(Ordering::Acquire);
        if hidden && self.loupe.is_none() {
            // `drawn` garde les zones d'avant : la prochaine image peut encore contenir
            // l'overlay, ou pas encore, et elles doivent rester ignorées dans les deux cas.
            return;
        }
        let ctx = ui.ctx().clone();
        let screen = ui.max_rect();
        let ppp = ctx.pixels_per_point();
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("ostranslator"),
        ));

        // Loupe : le cadre (hors de la zone capturée) reste affiché même pendant une
        // capture en mode hide ; seules les traductions s'effacent.
        let mut origin = (0, 0);
        let mut clip = screen;
        if let Some(lp) = self.loupe.as_mut() {
            if self.shared.selecting.swap(false, Ordering::AcqRel) {
                self.shared.set_status(
                    "Déplace la loupe par sa barre, agrandis-la par ses bords",
                    false,
                );
            }
            let status = {
                let st = self.shared.state.lock().unwrap();
                st.status.as_ref().and_then(|s| {
                    let age = s.at.elapsed().as_secs_f32();
                    if !s.error && age < STATUS_SECS {
                        ctx.request_repaint_after(Duration::from_secs_f32(
                            STATUS_SECS - age + 0.05,
                        ));
                    }
                    (s.error || age < STATUS_SECS).then(|| (s.text.clone(), s.error))
                })
            };
            let layout = lp.ui(&ctx, &painter, screen, &self.shared, status);
            origin = lp.window_origin(&ctx).unwrap_or((0, 0));
            clip = layout.inner;
            if hidden {
                return;
            }
        } else {
            self.region_selection(&ctx, &painter, screen, ppp);
        }
        let painter = painter.with_clip_rect(clip);

        let dt = ctx.input(|i| i.stable_dt).clamp(0.0, 0.1);
        // Un texte resté identique après traduction n'est pas redessiné par-dessus lui-même.
        let blocks: Vec<RenderBlock> = self
            .shared
            .state
            .lock()
            .unwrap()
            .blocks
            .iter()
            .filter(|b| !b.is_untranslated())
            .cloned()
            .collect();
        let animating = self.step(&blocks, dt);
        let mut drawn = Vec::with_capacity(self.shown.len() + 1);
        let mut order: Vec<&Shown> = self.shown.values().collect();
        order.sort_by_key(|s| s.block.id);
        for s in order {
            let mut b = s.block.clone();
            // Coordonnées de l'écran capturé → fenêtre (la loupe n'est pas en haut à gauche).
            b.x = s.x - origin.0 as f32;
            b.y = s.y - origin.1 as f32;
            let r = draw_block(&painter, &b, ppp, self.font_scale, self.bg_alpha, s.alpha);
            drawn.push(to_physical(r.intersect(clip), ppp).translate(origin.0, origin.1));
        }
        if animating {
            ctx.request_repaint();
        }

        if self.loupe.is_some() {
            // Le message s'affiche dans la barre de la loupe.
            *self.shared.drawn.lock().unwrap() = drawn;
            return;
        }
        let st = self.shared.state.lock().unwrap();

        if let Some(s) = &st.status {
            let age = s.at.elapsed().as_secs_f32();
            let region = *self.shared.region.lock().unwrap();
            if let Some(r) = region.filter(|_| age < STATUS_SECS && self.live) {
                // Juste à l'extérieur de la zone : jamais dans les captures.
                let rect = Rect::from_min_size(
                    Pos2::new(r.x as f32 / ppp, r.y as f32 / ppp),
                    Vec2::new(r.w as f32 / ppp, r.h as f32 / ppp),
                )
                .expand(3.0);
                painter.rect_stroke(
                    rect,
                    4.0,
                    egui::Stroke::new(2.0, Color32::from_rgba_unmultiplied(80, 170, 255, 200)),
                    egui::StrokeKind::Outside,
                );
            }
            if s.error || age < STATUS_SECS {
                let color = if s.error {
                    Color32::from_rgb(255, 140, 130)
                } else {
                    Color32::from_gray(235)
                };
                let galley =
                    painter.layout(s.text.clone(), FontId::proportional(13.0), color, 520.0);
                let pos = screen.right_bottom() - galley.size() - Vec2::splat(18.0);
                let pill = Rect::from_min_size(pos, galley.size()).expand(7.0);
                painter.rect_filled(pill, 6.0, Color32::from_black_alpha(210));
                drawn.push(to_physical(pill, ppp));
                painter.galley(pos, galley, color);
                if !s.error {
                    ctx.request_repaint_after(Duration::from_secs_f32(STATUS_SECS - age + 0.05));
                }
            }
        }
        drop(st);
        *self.shared.drawn.lock().unwrap() = drawn;
    }
}

fn to_physical(r: Rect, ppp: f32) -> vision::Rect {
    let x0 = (r.min.x * ppp).floor() as i32;
    let y0 = (r.min.y * ppp).floor() as i32;
    let x1 = (r.max.x * ppp).ceil() as i32;
    let y1 = (r.max.y * ppp).ceil() as i32;
    vision::Rect::new(x0, y0, x1 - x0, y1 - y0)
}

/// Dessine une traduction par-dessus le texte d'origine, en réduisant la police si elle déborde.
/// Renvoie la zone couverte (points egui).
fn draw_block(
    painter: &egui::Painter,
    b: &RenderBlock,
    ppp: f32,
    scale: f32,
    bg_alpha: u8,
    alpha: f32,
) -> Rect {
    let rect = Rect::from_min_size(
        Pos2::new(b.x / ppp, b.y / ppp),
        Vec2::new(b.w / ppp, b.h / ppp),
    );
    let a = alpha.clamp(0.0, 1.0);
    let fg = Color32::from_rgba_unmultiplied(b.fg[0], b.fg[1], b.fg[2], (a * 255.0) as u8);
    let wrap = rect.width().max(40.0);
    let mut size = (b.line_height / ppp * 0.85 * scale).clamp(MIN_FONT, 96.0);
    let mut galley = painter.layout(b.text.clone(), FontId::proportional(size), fg, wrap);
    for _ in 0..8 {
        if galley.size().y <= rect.height() * 1.15 || size <= MIN_FONT {
            break;
        }
        size = (size * 0.88).max(MIN_FONT);
        galley = painter.layout(b.text.clone(), FontId::proportional(size), fg, wrap);
    }
    let bg =
        Color32::from_rgba_unmultiplied(b.bg[0], b.bg[1], b.bg[2], (bg_alpha as f32 * a) as u8);
    let backdrop = Rect::from_min_size(rect.min, galley.size().max(rect.size())).expand(2.0);
    painter.rect_filled(backdrop, 3.0, bg);
    painter.galley_with_override_text_color(rect.min, galley, fg);
    backdrop
}

fn setup_hotkeys(
    cfg: &OverlayConfig,
    shared: Arc<Shared>,
    ctx: egui::Context,
) -> Result<GlobalHotKeyManager> {
    let toggle: HotKey = cfg
        .hotkey_toggle
        .parse()
        .with_context(|| format!("raccourci invalide : {}", cfg.hotkey_toggle))?;
    let quit: HotKey = cfg
        .hotkey_quit
        .parse()
        .with_context(|| format!("raccourci invalide : {}", cfg.hotkey_quit))?;
    let region: HotKey = cfg
        .hotkey_region
        .parse()
        .with_context(|| format!("raccourci invalide : {}", cfg.hotkey_region))?;
    let manager = GlobalHotKeyManager::new().context("gestionnaire de raccourcis")?;
    manager
        .register(region)
        .with_context(|| format!("{} déjà utilisé ?", cfg.hotkey_region))?;
    manager
        .register(toggle)
        .with_context(|| format!("{} déjà utilisé ?", cfg.hotkey_toggle))?;
    manager
        .register(quit)
        .with_context(|| format!("{} déjà utilisé ?", cfg.hotkey_quit))?;

    let (toggle_id, quit_id, region_id) = (toggle.id(), quit.id(), region.id());
    GlobalHotKeyEvent::set_event_handler(Some(move |ev: GlobalHotKeyEvent| {
        if ev.state() != HotKeyState::Pressed {
            return;
        }
        if ev.id() == toggle_id {
            let enabled = !shared.enabled.fetch_xor(true, Ordering::SeqCst);
            shared.set_status(
                if enabled {
                    "Traduction activée"
                } else {
                    "Traduction en pause"
                },
                false,
            );
        } else if ev.id() == quit_id {
            shared.quit.store(true, Ordering::SeqCst);
        } else if ev.id() == region_id {
            let was = shared.selecting.fetch_xor(true, Ordering::SeqCst);
            if was {
                shared.set_status("Sélection annulée", false);
            }
        }
        ctx.request_repaint();
    }));
    Ok(manager)
}

pub fn run(cfg: Config, info: MonitorInfo, processor: Processor) -> Result<()> {
    let shared = Arc::new(Shared::new(cfg.overlay.start_enabled));
    *shared.region.lock().unwrap() = cfg.capture.region.filter(|_| cfg.capture.live);
    let scale = if info.scale_factor > 0.0 {
        info.scale_factor
    } else {
        1.0
    };

    // La loupe a besoin de connaître la position de sa fenêtre : X11/XWayland ou Windows.
    #[cfg(target_os = "linux")]
    let position_known = cfg.overlay.force_x11 && std::env::var_os("DISPLAY").is_some();
    #[cfg(not(target_os = "linux"))]
    let position_known = true;
    let use_loupe = cfg.capture.live && cfg.overlay.loupe && position_known;
    if cfg.capture.live && cfg.overlay.loupe && !position_known {
        tracing::warn!("loupe indisponible sous Wayland natif : couche sur tout l'écran");
    }
    // Fenêtre en pixels physiques, relative à l'écran : la loupe, ou tout l'écran.
    let win = if use_loupe {
        let r = loupe::initial_rect(info.width, info.height);
        // Zone traduite avant la première image : l'intérieur du cadre.
        let (bar, line) = (
            (loupe::BAR * scale).round() as i32,
            (2.0 * scale).round() as i32,
        );
        *shared.region.lock().unwrap() = Some(Region {
            x: r.x + line,
            y: r.y + bar,
            w: (r.w as i32 - 2 * line).max(8) as u32,
            h: (r.h as i32 - bar - line).max(8) as u32,
        });
        r
    } else {
        Region {
            x: 0,
            y: 0,
            w: info.width,
            h: info.height,
        }
    };

    let viewport = egui::ViewportBuilder::default()
        .with_title("OSTranslator")
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top()
        .with_mouse_passthrough(!use_loupe)
        .with_taskbar(false)
        .with_active(false)
        .with_resizable(use_loupe)
        .with_min_inner_size(if use_loupe {
            loupe::MIN_SIZE
        } else {
            Vec2::ZERO
        })
        .with_position([
            (info.x + win.x) as f32 / scale,
            (info.y + win.y) as f32 / scale,
        ])
        .with_inner_size([win.w as f32 / scale, win.h as f32 / scale]);

    #[allow(unused_mut)]
    let mut options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    #[cfg(target_os = "linux")]
    if cfg.overlay.force_x11 && std::env::var_os("DISPLAY").is_some() {
        options.event_loop_builder = Some(Box::new(|builder| {
            use winit::platform::x11::EventLoopBuilderExtX11;
            builder.with_x11();
        }));
    }

    let worker_handle: Arc<Mutex<Option<std::thread::JoinHandle<()>>>> = Arc::default();
    let worker_slot = worker_handle.clone();
    let shared_app = shared.clone();

    eframe::run_native(
        "OSTranslator",
        options,
        Box::new(move |cc| {
            // Placement exact en pixels physiques (les tailles egui sont logiques).
            if let Some(window) = cc.winit_window() {
                window.set_outer_position(winit::dpi::PhysicalPosition::new(
                    info.x + win.x,
                    info.y + win.y,
                ));
                let _ = window.request_inner_size(winit::dpi::PhysicalSize::new(win.w, win.h));
            }
            let loupe = use_loupe.then(|| Loupe::new((info.x, info.y), input_region(cc)));

            let excluded = platform::prepare_overlay(cc).unwrap_or_else(|e| {
                tracing::warn!("préparation de la fenêtre : {e:#}");
                false
            });
            let hide_mode = match cfg.capture.mode {
                CaptureMode::Auto => !excluded,
                CaptureMode::Hide => true,
                CaptureMode::Exclude => {
                    if !excluded {
                        tracing::warn!(
                            "mode exclude indisponible sur ce système, passage en mode hide"
                        );
                    }
                    !excluded
                }
            };
            tracing::info!(
                "écran {} ({}x{} @ {},{}), mode {}, {}",
                info.index,
                info.width,
                info.height,
                info.x,
                info.y,
                if hide_mode { "hide" } else { "exclude" },
                if cfg.capture.live {
                    format!("direct à {} fps", cfg.capture.fps)
                } else {
                    format!("une passe toutes les {} ms", cfg.capture.interval_ms)
                }
            );

            let hotkeys = match setup_hotkeys(&cfg.overlay, shared_app.clone(), cc.egui_ctx.clone())
            {
                Ok(m) => {
                    shared_app.set_status(
                        format!(
                            "OSTranslator : {} pause/reprise, {} zone, {} quitter",
                            cfg.overlay.hotkey_toggle,
                            cfg.overlay.hotkey_region,
                            cfg.overlay.hotkey_quit
                        ),
                        false,
                    );
                    Some(m)
                }
                Err(e) => {
                    tracing::warn!("raccourcis globaux indisponibles : {e:#}");
                    shared_app.set_status(format!("Raccourcis indisponibles : {e:#}"), false);
                    None
                }
            };

            let tray = crate::tray::spawn(shared_app.clone(), cc.egui_ctx.clone())
                .inspect_err(|e| tracing::warn!("icône de barre système indisponible : {e:#}"))
                .ok();

            let ctx = cc.egui_ctx.clone();
            let handle = if cfg.capture.live {
                LiveEngine {
                    monitor_index: info.index,
                    processor,
                    shared: shared_app.clone(),
                    hide_mode,
                    config: cfg.clone(),
                    wake: Arc::new(move || ctx.request_repaint()),
                    replay: None,
                }
                .spawn()
            } else {
                Worker {
                    monitor_index: info.index,
                    processor,
                    shared: shared_app.clone(),
                    hide_mode,
                    config: cfg.clone(),
                    wake: Box::new(move || ctx.request_repaint()),
                }
                .spawn()
            };
            *worker_slot.lock().unwrap() = Some(handle);

            Ok(Box::new(OverlayApp {
                shared: shared_app,
                bg_alpha: (cfg.overlay.background_opacity.clamp(0.0, 1.0) * 255.0) as u8,
                font_scale: cfg.overlay.font_scale.clamp(0.3, 4.0),
                animate: cfg.overlay.animate,
                shown: HashMap::new(),
                live: cfg.capture.live,
                capturing_mouse: false,
                drag_start: None,
                loupe,
                _hotkeys: hotkeys,
                _tray: tray,
            }))
        }),
    )
    .map_err(|e| anyhow!("fenêtre overlay : {e}"))?;

    // La boucle s'arrête à sa prochaine itération ; on n'attend pas un OCR en cours.
    shared.quit.store(true, Ordering::SeqCst);
    drop(worker_handle);
    Ok(())
}

/// Région de saisie de la loupe : la fenêtre X11 sous Linux.
#[cfg(target_os = "linux")]
fn input_region(cc: &eframe::CreationContext<'_>) -> InputRegion {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let window = cc.window_handle().ok().and_then(|h| match h.as_raw() {
        RawWindowHandle::Xlib(h) => Some(h.window as u32),
        RawWindowHandle::Xcb(h) => Some(h.window.get()),
        _ => None,
    });
    InputRegion::new(window)
}

#[cfg(not(target_os = "linux"))]
fn input_region(_cc: &eframe::CreationContext<'_>) -> InputRegion {
    InputRegion::new()
}
