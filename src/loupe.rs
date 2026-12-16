//! Loupe : cadre transparent que l'on déplace et redimensionne à la souris, et qui ne
//! traduit que ce qu'il y a dessous.
//!
//! La fenêtre n'occupe que la loupe. Seuls sa barre et ses bords reçoivent la souris :
//! l'intérieur laisse passer les clics vers l'application en dessous (Linux : région de
//! saisie X11 « shape » ; Windows : la fenêtre laisse passer les clics dès que le curseur
//! n'est pas sur la barre ou un bord).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Color32, CursorIcon, FontId, Pos2, Rect, ResizeDirection, Stroke, StrokeKind, Vec2,
    ViewportCommand,
};

use crate::config::Region;
use crate::pipeline::Shared;

/// Hauteur de la barre (points).
pub const BAR: f32 = 24.0;
/// Bande des bords où l'on attrape la loupe pour la redimensionner (points).
pub const GRIP: f32 = 7.0;
/// Épaisseur du trait du cadre (points).
const LINE: f32 = 2.0;
/// Taille minimale de la loupe (points).
pub const MIN_SIZE: Vec2 = Vec2::new(180.0, 90.0);
const ACCENT: Color32 = Color32::from_rgb(80, 170, 255);
/// Délai avant d'enregistrer la position après un déplacement.
const SAVE_DELAY: Duration = Duration::from_millis(800);

/// Fichier où la loupe retient sa place (pixels physiques, relatifs à l'écran).
fn state_path() -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("ostranslator").join("loupe"))
}

/// Place enregistrée de la loupe, ou une place par défaut : bas de l'écran, là où
/// s'affichent les sous-titres et les boîtes de dialogue.
pub fn initial_rect(screen_w: u32, screen_h: u32) -> Region {
    let saved = state_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| s.trim().parse::<Region>().ok());
    let (sw, sh) = (screen_w as i32, screen_h as i32);
    match saved {
        Some(r) if r.w >= 100 && r.h >= 60 && r.x < sw - 40 && r.y < sh - 40 => Region {
            x: r.x.max(0),
            y: r.y.max(0),
            w: r.w.min(screen_w),
            h: r.h.min(screen_h),
        },
        _ => {
            let w = (sw * 6 / 10).max(200);
            let h = (sh * 3 / 10).max(120);
            Region {
                x: (sw - w) / 2,
                y: sh - h - sh / 10,
                w: w as u32,
                h: h as u32,
            }
        }
    }
}

fn save_rect(r: Region) {
    let Some(path) = state_path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&path, format!("{},{},{},{}\n", r.x, r.y, r.w, r.h));
}

/// Zones de la loupe, en points dans la fenêtre.
pub struct Layout {
    pub bar: Rect,
    /// Intérieur, sous la barre et dans le cadre : la zone traduite.
    pub inner: Rect,
    pause: Rect,
    close: Rect,
}

impl Layout {
    pub fn new(window: Rect) -> Self {
        let bar = Rect::from_min_size(window.min, Vec2::new(window.width(), BAR));
        let inner = Rect::from_min_max(
            Pos2::new(window.min.x + LINE, bar.max.y),
            window.max - Vec2::splat(LINE),
        );
        let b = BAR - 6.0;
        let close = Rect::from_min_size(
            Pos2::new(bar.max.x - b - 4.0, bar.min.y + 3.0),
            Vec2::splat(b),
        );
        let pause = close.translate(Vec2::new(-(b + 4.0), 0.0));
        Self {
            bar,
            inner,
            pause,
            close,
        }
    }

    /// Bord sous le pointeur (redimensionnement), s'il y en a un.
    fn edge(window: Rect, p: Pos2) -> Option<ResizeDirection> {
        let left = p.x < window.min.x + GRIP;
        let right = p.x > window.max.x - GRIP;
        let top = p.y < window.min.y + GRIP / 2.0;
        let bottom = p.y > window.max.y - GRIP;
        Some(match (left, right, top, bottom) {
            (true, _, true, _) => ResizeDirection::NorthWest,
            (_, true, true, _) => ResizeDirection::NorthEast,
            (true, _, _, true) => ResizeDirection::SouthWest,
            (_, true, _, true) => ResizeDirection::SouthEast,
            (true, ..) => ResizeDirection::West,
            (_, true, ..) => ResizeDirection::East,
            (_, _, true, _) => ResizeDirection::North,
            (.., true) => ResizeDirection::South,
            _ => return None,
        })
    }

    /// Zones qui reçoivent la souris (pixels physiques, dans la fenêtre) : la barre et
    /// les bandes des bords. Le reste laisse passer les clics.
    pub fn input_rects(window: Rect, ppp: f32) -> Vec<[i32; 4]> {
        let px = |v: f32| (v * ppp).round() as i32;
        let (w, h) = (px(window.width()), px(window.height()));
        let (bar, grip) = (px(BAR), px(GRIP).max(2));
        vec![
            [0, 0, w, bar],
            [0, bar, grip, h - bar],
            [w - grip, bar, grip, h - bar],
            [grip, h - grip, w - 2 * grip, grip],
        ]
    }
}

fn cursor_for(dir: ResizeDirection) -> CursorIcon {
    match dir {
        ResizeDirection::North => CursorIcon::ResizeNorth,
        ResizeDirection::South => CursorIcon::ResizeSouth,
        ResizeDirection::East => CursorIcon::ResizeEast,
        ResizeDirection::West => CursorIcon::ResizeWest,
        ResizeDirection::NorthEast => CursorIcon::ResizeNorthEast,
        ResizeDirection::NorthWest => CursorIcon::ResizeNorthWest,
        ResizeDirection::SouthEast => CursorIcon::ResizeSouthEast,
        ResizeDirection::SouthWest => CursorIcon::ResizeSouthWest,
    }
}

pub struct Loupe {
    /// Coin de l'écran capturé, en pixels physiques (bureau).
    monitor_origin: (i32, i32),
    input: InputRegion,
    /// Dernière taille de fenêtre dont la région de saisie a été posée (pixels physiques).
    shaped: Option<(i32, i32)>,
    last_window: Option<Region>,
    save_at: Option<Instant>,
}

impl Loupe {
    pub fn new(monitor_origin: (i32, i32), input: InputRegion) -> Self {
        Self {
            monitor_origin,
            input,
            shaped: None,
            last_window: None,
            save_at: None,
        }
    }

    /// Coin de la fenêtre en pixels physiques, relatif à l'écran capturé.
    /// `None` tant que le système n'a pas donné la position de la fenêtre.
    pub fn window_origin(&self, ctx: &egui::Context) -> Option<(i32, i32)> {
        let ppp = ctx.pixels_per_point();
        let r = ctx.input(|i| i.viewport().inner_rect)?;
        Some((
            (r.min.x * ppp).round() as i32 - self.monitor_origin.0,
            (r.min.y * ppp).round() as i32 - self.monitor_origin.1,
        ))
    }

    /// Dessine le cadre, gère la souris, et met à jour la zone traduite.
    /// `status` : message à afficher dans la barre.
    pub fn ui(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        window: Rect,
        shared: &Arc<Shared>,
        status: Option<(String, bool)>,
    ) -> Layout {
        let ppp = ctx.pixels_per_point();
        let layout = Layout::new(window);
        let size_px = (
            (window.width() * ppp).round() as i32,
            (window.height() * ppp).round() as i32,
        );
        if self.shaped != Some(size_px) {
            self.input.set(&Layout::input_rects(window, ppp));
            self.shaped = Some(size_px);
        }

        // Zone traduite : l'intérieur du cadre, en pixels de l'écran capturé.
        if let Some(origin) = self.window_origin(ctx) {
            let px = |v: f32| (v * ppp).round() as i32;
            let inner = Region {
                x: origin.0 + px(layout.inner.min.x),
                y: origin.1 + px(layout.inner.min.y),
                w: px(layout.inner.width()).max(1) as u32,
                h: px(layout.inner.height()).max(1) as u32,
            };
            let mut region = shared.region.lock().unwrap();
            if *region != Some(inner) {
                *region = Some(inner);
            }
            drop(region);
            let win = Region {
                x: origin.0,
                y: origin.1,
                w: size_px.0 as u32,
                h: size_px.1 as u32,
            };
            if self.last_window != Some(win) {
                if self.last_window.is_some() {
                    self.save_at = Some(Instant::now() + SAVE_DELAY);
                }
                self.last_window = Some(win);
            }
        }
        if self.save_at.is_some_and(|t| Instant::now() >= t) {
            self.save_at = None;
            if let Some(w) = self.last_window {
                save_rect(w);
            }
        }
        if let Some(t) = self.save_at {
            ctx.request_repaint_after(t.saturating_duration_since(Instant::now()));
        }

        // Le cadre.
        let enabled = shared.enabled.load(Ordering::Relaxed);
        painter.rect_filled(
            layout.bar,
            0.0,
            Color32::from_rgba_unmultiplied(18, 22, 30, 225),
        );
        painter.rect_stroke(
            Rect::from_min_max(layout.bar.min, window.max),
            0.0,
            Stroke::new(LINE, if enabled { ACCENT } else { Color32::GRAY }),
            StrokeKind::Inside,
        );
        let (label, color) = match status {
            Some((text, true)) => (text, Color32::from_rgb(255, 140, 130)),
            Some((text, false)) => (text, Color32::from_gray(225)),
            None if enabled => ("OSTranslator".to_string(), Color32::from_gray(200)),
            None => (
                "OSTranslator : en pause".to_string(),
                Color32::from_gray(160),
            ),
        };
        let text_room = (layout.pause.min.x - layout.bar.min.x - 14.0).max(20.0);
        let mut job =
            egui::text::LayoutJob::simple_singleline(label, FontId::proportional(12.5), color);
        job.wrap = egui::text::TextWrapping::truncate_at_width(text_room);
        let galley = painter.layout_job(job);
        painter.galley(
            Pos2::new(
                layout.bar.min.x + 8.0,
                layout.bar.center().y - galley.size().y / 2.0,
            ),
            galley,
            color,
        );

        let (pos, pressed) = ctx.input(|i| (i.pointer.hover_pos(), i.pointer.primary_pressed()));
        let hover = |r: Rect| pos.is_some_and(|p| r.contains(p));
        for (r, hot) in [
            (layout.pause, hover(layout.pause)),
            (layout.close, hover(layout.close)),
        ] {
            if hot {
                painter.rect_filled(r, 4.0, Color32::from_white_alpha(40));
            }
        }
        // Pause / reprise.
        let c = layout.pause.center();
        let icon = Color32::from_gray(235);
        if enabled {
            for dx in [-3.5, 2.0] {
                painter.rect_filled(
                    Rect::from_min_size(Pos2::new(c.x + dx, c.y - 5.0), Vec2::new(2.5, 10.0)),
                    0.0,
                    icon,
                );
            }
        } else {
            painter.add(egui::Shape::convex_polygon(
                vec![
                    Pos2::new(c.x - 3.5, c.y - 5.5),
                    Pos2::new(c.x + 5.0, c.y),
                    Pos2::new(c.x - 3.5, c.y + 5.5),
                ],
                icon,
                Stroke::NONE,
            ));
        }
        // Fermer.
        let c = layout.close.center();
        let stroke = Stroke::new(1.8, icon);
        painter.line_segment([c - Vec2::splat(4.5), c + Vec2::splat(4.5)], stroke);
        painter.line_segment([c + Vec2::new(-4.5, 4.5), c + Vec2::new(4.5, -4.5)], stroke);

        // Souris : boutons, bords (redimensionner), barre (déplacer).
        if let Some(p) = pos {
            let edge =
                Layout::edge(window, p).filter(|_| !hover(layout.pause) && !hover(layout.close));
            if let Some(dir) = edge {
                ctx.set_cursor_icon(cursor_for(dir));
            } else if hover(layout.pause) || hover(layout.close) {
                ctx.set_cursor_icon(CursorIcon::PointingHand);
            } else if layout.bar.contains(p) {
                ctx.set_cursor_icon(CursorIcon::Grab);
            }
            if pressed {
                if hover(layout.close) {
                    shared.quit.store(true, Ordering::SeqCst);
                } else if hover(layout.pause) {
                    let now = !shared.enabled.fetch_xor(true, Ordering::SeqCst);
                    shared.set_status(
                        if now {
                            "Traduction activée"
                        } else {
                            "Traduction en pause"
                        },
                        false,
                    );
                } else if let Some(dir) = edge {
                    ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
                } else if layout.bar.contains(p) {
                    ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                }
            }
        }
        self.input.poll(ctx, window, ppp);
        layout
    }
}

/// Partie de la fenêtre qui reçoit la souris.
pub struct InputRegion {
    #[cfg(target_os = "linux")]
    x11: Option<(x11rb::rust_connection::RustConnection, u32)>,
    #[cfg(windows)]
    passthrough: Option<bool>,
}

impl InputRegion {
    /// Linux : `window` est l'identifiant X11 de la fenêtre (None : Wayland natif, ou
    /// connexion impossible ; toute la fenêtre reçoit alors la souris).
    #[cfg(target_os = "linux")]
    pub fn new(window: Option<u32>) -> Self {
        let x11 = window.and_then(|w| match x11rb::connect(None) {
            Ok((conn, _)) => Some((conn, w)),
            Err(e) => {
                tracing::warn!("connexion X11 pour la loupe : {e}");
                None
            }
        });
        Self { x11 }
    }

    #[cfg(windows)]
    pub fn new() -> Self {
        Self { passthrough: None }
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    pub fn new() -> Self {
        Self {}
    }

    /// Pose la région de saisie (pixels physiques, dans la fenêtre).
    #[allow(unused_variables)]
    fn set(&mut self, rects: &[[i32; 4]]) {
        #[cfg(target_os = "linux")]
        if let Some((conn, window)) = &self.x11 {
            use x11rb::connection::Connection;
            use x11rb::protocol::shape::{self, ConnectionExt as _};
            use x11rb::protocol::xproto::{ClipOrdering, Rectangle};
            let rects: Vec<Rectangle> = rects
                .iter()
                .filter(|r| r[2] > 0 && r[3] > 0)
                .map(|r| Rectangle {
                    x: r[0] as i16,
                    y: r[1] as i16,
                    width: r[2] as u16,
                    height: r[3] as u16,
                })
                .collect();
            let res = conn
                .shape_rectangles(
                    shape::SO::SET,
                    shape::SK::INPUT,
                    ClipOrdering::UNSORTED,
                    *window,
                    0,
                    0,
                    &rects,
                )
                .map_err(|e| e.to_string())
                .and_then(|c| c.check().map_err(|e| e.to_string()))
                .and_then(|_| conn.flush().map_err(|e| e.to_string()));
            if let Err(e) = res {
                tracing::warn!("région de saisie de la loupe : {e}");
            }
        }
    }

    /// Windows : pas de région de saisie ; la fenêtre laisse passer les clics tant que le
    /// curseur n'est pas sur la barre ou un bord (position lue à chaque image).
    #[allow(unused_variables)]
    fn poll(&mut self, ctx: &egui::Context, window: Rect, ppp: f32) {
        #[cfg(windows)]
        {
            use windows::Win32::Foundation::POINT;
            use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
            let Some(inner) = ctx.input(|i| i.viewport().inner_rect) else {
                return;
            };
            let mut p = POINT::default();
            if unsafe { GetCursorPos(&mut p) }.is_err() {
                return;
            }
            let local = Pos2::new(p.x as f32 / ppp, p.y as f32 / ppp) - inner.min.to_vec2();
            let local = Pos2::new(local.x, local.y);
            let over = window.contains(local)
                && Layout::input_rects(window, ppp).iter().any(|r| {
                    let (x, y) = (local.x * ppp, local.y * ppp);
                    x >= r[0] as f32
                        && x < (r[0] + r[2]) as f32
                        && y >= r[1] as f32
                        && y < (r[1] + r[3]) as f32
                });
            let passthrough = !over && !ctx.input(|i| i.pointer.any_down());
            if self.passthrough != Some(passthrough) {
                self.passthrough = Some(passthrough);
                ctx.send_viewport_cmd(ViewportCommand::MousePassthrough(passthrough));
            }
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }
}
