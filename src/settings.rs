//! Fenêtre de réglages (`ostranslator --settings`) : édite et enregistre le fichier TOML.
//!
//! Processus séparé de l'overlay, fenêtre normale décorée. Avec
//! `OSTRANSLATOR_SETTINGS_NOTIFY=1`, chaque enregistrement réussi écrit la ligne `saved`
//! sur stdout : le processus principal s'en sert pour relancer l'overlay.

use std::io::Write;
use std::path::PathBuf;

use anyhow::{Result, anyhow};
use eframe::egui;
use global_hotkey::hotkey::HotKey;

use crate::capture::MonitorInfo;
use crate::config::{self, CaptureMode, Config, Engine, Region};

/// Langues proposées dans les listes (code ISO 639-1, nom français).
const LANGUAGES: &[(&str, &str)] = &[
    ("en", "Anglais"),
    ("fr", "Français"),
    ("es", "Espagnol"),
    ("de", "Allemand"),
    ("it", "Italien"),
    ("pt", "Portugais"),
    ("ru", "Russe"),
    ("ja", "Japonais"),
    ("zh", "Chinois"),
    ("ko", "Coréen"),
    ("ar", "Arabe"),
    ("nl", "Néerlandais"),
    ("pl", "Polonais"),
    ("tr", "Turc"),
    ("uk", "Ukrainien"),
    ("vi", "Vietnamien"),
    ("sv", "Suédois"),
    ("cs", "Tchèque"),
    ("el", "Grec"),
    ("hi", "Hindi"),
    ("id", "Indonésien"),
    ("th", "Thaï"),
];

/// Zone proposée quand on coche « limiter à une zone » pour la première fois.
const DEFAULT_REGION: Region = Region {
    x: 0,
    y: 0,
    w: 800,
    h: 200,
};

const ERROR: egui::Color32 = egui::Color32::from_rgb(230, 80, 70);
const SUCCESS: egui::Color32 = egui::Color32::from_rgb(80, 190, 100);
const WARNING: egui::Color32 = egui::Color32::from_rgb(230, 170, 60);

pub fn run(path: PathBuf, cfg: Config) -> Result<()> {
    let viewport = egui::ViewportBuilder::default()
        .with_title("OSTranslator — Réglages")
        .with_app_id("ostranslator-settings")
        .with_inner_size([560.0, 640.0])
        .with_min_inner_size([420.0, 360.0])
        .with_icon(std::sync::Arc::new(crate::tray::window_icon()));
    // Pas de `with_x11()` ici : contrairement à l'overlay, une fenêtre normale
    // fonctionne très bien en Wayland natif.
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    let app = SettingsApp::new(path, cfg);
    eframe::run_native(
        "OSTranslator — Réglages",
        options,
        Box::new(move |_cc| Ok(Box::new(app))),
    )
    .map_err(|e| anyhow!("fenêtre de réglages : {e}"))
}

struct SettingsApp {
    path: PathBuf,
    /// Dernière version chargée ou enregistrée.
    saved: Config,
    /// Version en cours d'édition.
    cfg: Config,
    show_api_key: bool,
    monitors: std::result::Result<Vec<MonitorInfo>, String>,
    /// Zone mémorisée quand on décoche « limiter à une zone », reproposée ensuite.
    last_region: Region,
    /// Message de la barre du bas : texte, erreur ?
    status: Option<(String, bool)>,
    notify: bool,
}

impl SettingsApp {
    fn new(path: PathBuf, cfg: Config) -> Self {
        let monitors = crate::capture::list_monitors().map_err(|e| format!("{e:#}"));
        Self {
            path,
            last_region: cfg.capture.region.unwrap_or(DEFAULT_REGION),
            saved: cfg.clone(),
            cfg,
            show_api_key: false,
            monitors,
            status: None,
            notify: std::env::var("OSTRANSLATOR_SETTINGS_NOTIFY").is_ok_and(|v| v == "1"),
        }
    }

    fn dirty(&self) -> bool {
        // Config n'implémente pas PartialEq : la sérialisation suffit (fichier minuscule).
        toml::to_string(&self.cfg).ok() != toml::to_string(&self.saved).ok()
    }

    fn save(&mut self) {
        match config::save(&self.path, &self.cfg) {
            Ok(()) => {
                self.saved = self.cfg.clone();
                let msg = if self.notify {
                    "Réglages enregistrés : appliqués à la fermeture de cette fenêtre"
                } else {
                    "Réglages enregistrés"
                };
                self.status = Some((msg.into(), false));
                if self.notify {
                    let mut out = std::io::stdout().lock();
                    let _ = writeln!(out, "saved");
                    let _ = out.flush();
                }
            }
            Err(e) => self.status = Some((format!("Échec de l'enregistrement : {e:#}"), true)),
        }
    }

    fn translate_section(&mut self, ui: &mut egui::Ui) {
        let t = &mut self.cfg.translate;
        grid(ui, "grille_traduction", |ui| {
            ui.label("Moteur");
            egui::ComboBox::from_id_salt("moteur")
                .selected_text(engine_label(t.engine))
                .show_ui(ui, |ui| {
                    for e in [
                        Engine::Libretranslate,
                        Engine::Google,
                        Engine::Deepl,
                        Engine::Debug,
                    ] {
                        ui.selectable_value(&mut t.engine, e, engine_label(e));
                    }
                });
            ui.end_row();

            ui.label("Langue source");
            language_picker(ui, "langue_source", &mut t.source_lang, true);
            ui.end_row();

            ui.label("Langue cible");
            language_picker(ui, "langue_cible", &mut t.target_lang, false);
            ui.end_row();

            ui.label("");
            ui.checkbox(&mut t.ask_at_start, "Demander les langues au lancement");
            ui.end_row();

            ui.label("Clé API");
            ui.horizontal(|ui| {
                let mut key = t.api_key.clone().unwrap_or_default();
                let edit = egui::TextEdit::singleline(&mut key)
                    .password(!self.show_api_key)
                    .hint_text("variable d'environnement sinon")
                    .desired_width(220.0);
                if ui.add(edit).changed() {
                    t.api_key = Some(key).filter(|k| !k.trim().is_empty());
                }
                let label = if self.show_api_key {
                    "Masquer"
                } else {
                    "Afficher"
                };
                if ui.button(label).clicked() {
                    self.show_api_key = !self.show_api_key;
                }
            });
            ui.end_row();

            let libre = t.engine == Engine::Libretranslate;
            ui.label("URL LibreTranslate");
            ui.add_enabled_ui(libre, |ui| {
                optional_text(ui, &mut t.url, "vide = serveur local", 260.0)
            });
            ui.end_row();

            ui.label("Serveur local");
            ui.add_enabled_ui(libre, |ui| {
                ui.checkbox(
                    &mut t.local_server,
                    "Lancer LibreTranslate avec OSTranslator",
                )
            });
            ui.end_row();

            ui.label("Port");
            ui.add_enabled_ui(libre && t.local_server, |ui| {
                ui.add(egui::DragValue::new(&mut t.server_port).range(1..=65535))
            });
            ui.end_row();
        });
        if t.engine == Engine::Deepl && t.resolved_api_key().is_none() {
            ui.colored_label(WARNING, "DeepL demande une clé API.");
        }
    }

    fn capture_section(&mut self, ui: &mut egui::Ui) {
        let c = &mut self.cfg.capture;
        grid(ui, "grille_capture", |ui| {
            ui.label("Écran");
            match &self.monitors {
                Ok(monitors) => {
                    let selected = match c.monitor {
                        None => "Écran principal".to_string(),
                        Some(i) => monitors
                            .iter()
                            .find(|m| m.index == i)
                            .map(monitor_label)
                            .unwrap_or_else(|| format!("{i} : introuvable")),
                    };
                    egui::ComboBox::from_id_salt("ecran")
                        .selected_text(selected)
                        .width(260.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut c.monitor, None, "Écran principal");
                            for m in monitors {
                                ui.selectable_value(
                                    &mut c.monitor,
                                    Some(m.index),
                                    monitor_label(m),
                                );
                            }
                        });
                }
                Err(e) => {
                    ui.horizontal(|ui| {
                        let mut chosen = c.monitor.is_some();
                        if ui.checkbox(&mut chosen, "Index").changed() {
                            c.monitor = chosen.then_some(0);
                        }
                        if let Some(i) = &mut c.monitor {
                            ui.add(egui::DragValue::new(i).range(0..=16));
                        } else {
                            ui.weak("écran principal");
                        }
                    })
                    .response
                    .on_hover_text(format!("Liste des écrans indisponible : {e}"));
                }
            }
            ui.end_row();

            ui.label("Mode direct");
            ui.checkbox(&mut c.live, "Capture continue, suivi du défilement");
            ui.end_row();

            ui.label("Images par seconde");
            ui.add_enabled(c.live, egui::Slider::new(&mut c.fps, 1..=30));
            ui.end_row();

            ui.label("Zone");
            let mut limited = c.region.is_some();
            if ui
                .checkbox(&mut limited, "Limiter à une zone de l'écran")
                .changed()
            {
                if let Some(r) = c.region {
                    self.last_region = r;
                }
                c.region = limited.then_some(self.last_region);
            }
            ui.end_row();

            if let Some(r) = &mut c.region {
                ui.label("");
                ui.horizontal(|ui| {
                    ui.label("x");
                    ui.add(egui::DragValue::new(&mut r.x));
                    ui.label("y");
                    ui.add(egui::DragValue::new(&mut r.y));
                    ui.label("l");
                    ui.add(egui::DragValue::new(&mut r.w).range(1..=u32::MAX));
                    ui.label("h");
                    ui.add(egui::DragValue::new(&mut r.h).range(1..=u32::MAX));
                });
                ui.end_row();
            }

            ui.label("Masquage de l'overlay");
            egui::ComboBox::from_id_salt("mode_capture")
                .selected_text(capture_mode_label(c.mode))
                .width(260.0)
                .show_ui(ui, |ui| {
                    for m in [CaptureMode::Auto, CaptureMode::Exclude, CaptureMode::Hide] {
                        ui.selectable_value(&mut c.mode, m, capture_mode_label(m));
                    }
                });
            ui.end_row();
        });
        ui.weak(format!(
            "Pixels physiques, relatifs à l'écran. {} choisit la zone à la souris pendant \
             la traduction. Zone utilisée en mode direct uniquement.",
            self.cfg.overlay.hotkey_region
        ));
    }

    fn ocr_section(&mut self, ui: &mut egui::Ui) {
        let o = &mut self.cfg.ocr;
        grid(ui, "grille_ocr", |ui| {
            ui.label("Langues Tesseract");
            optional_text(
                ui,
                &mut o.languages,
                "vide = d'après la langue source",
                220.0,
            )
            .on_hover_text("Ex. eng, eng+fra, jpn, chi_sim");
            ui.end_row();

            ui.label("Segmentation");
            egui::ComboBox::from_id_salt("psm")
                .selected_text(psm_label(o.psm))
                .show_ui(ui, |ui| {
                    for p in [3, 6, 11] {
                        ui.selectable_value(&mut o.psm, p, psm_label(p));
                    }
                });
            ui.end_row();

            ui.label("Confiance minimale");
            ui.add(egui::Slider::new(&mut o.min_confidence, 0.0..=100.0).fixed_decimals(0));
            ui.end_row();

            ui.label("Agrandissement");
            ui.horizontal(|ui| {
                // 0 = automatique : facteur choisi d'après la taille du texte déjà lu.
                let mut auto = o.upscale <= 0.0;
                if ui
                    .checkbox(&mut auto, "Automatique")
                    .on_hover_text("Agrandit selon la taille du texte déjà lu")
                    .changed()
                {
                    o.upscale = if auto { 0.0 } else { 2.0 };
                }
                if !auto {
                    ui.add(
                        egui::Slider::new(&mut o.upscale, 1.0..=3.0)
                            .step_by(0.1)
                            .suffix("×"),
                    )
                    .on_hover_text("2.0 aide pour le petit texte, mais coûte plus de CPU");
                }
            });
            ui.end_row();

            ui.label("Processus en parallèle");
            ui.horizontal(|ui| {
                ui.add(egui::DragValue::new(&mut o.threads).range(0..=64));
                ui.weak("0 = automatique");
            });
            ui.end_row();
        });
    }

    fn overlay_section(&mut self, ui: &mut egui::Ui) {
        let o = &mut self.cfg.overlay;
        grid(ui, "grille_affichage", |ui| {
            ui.label("Opacité du fond");
            ui.add(egui::Slider::new(&mut o.background_opacity, 0.0..=1.0).step_by(0.05));
            ui.end_row();

            ui.label("Taille du texte");
            ui.add(
                egui::Slider::new(&mut o.font_scale, 0.5..=3.0)
                    .step_by(0.05)
                    .suffix("×"),
            );
            ui.end_row();

            ui.label("Animations");
            ui.checkbox(&mut o.animate, "Glissement et fondu des traductions");
            ui.end_row();

            ui.label("Démarrage");
            ui.checkbox(&mut o.start_enabled, "Traduction active au lancement");
            ui.end_row();

            ui.label("X11 forcé");
            ui.checkbox(&mut o.force_x11, "Overlay via X11/XWayland (Linux)")
                .on_hover_text(
                    "Wayland natif ne permet ni de positionner l'overlay \
                     ni de le garder au premier plan",
                );
            ui.end_row();
        });
    }

    fn hotkeys_section(&mut self, ui: &mut egui::Ui) {
        let o = &mut self.cfg.overlay;
        let errors = hotkey_errors([&o.hotkey_toggle, &o.hotkey_region, &o.hotkey_quit]);
        grid(ui, "grille_raccourcis", |ui| {
            let fields = [
                ("Pause / reprise", &mut o.hotkey_toggle),
                ("Choisir la zone", &mut o.hotkey_region),
                ("Quitter", &mut o.hotkey_quit),
            ];
            for ((label, value), error) in fields.into_iter().zip(&errors) {
                ui.label(label);
                ui.horizontal(|ui| {
                    let edit = egui::TextEdit::singleline(value)
                        .desired_width(160.0)
                        .text_color_opt(error.is_some().then_some(ERROR));
                    ui.add(edit);
                    if let Some(e) = error {
                        ui.colored_label(ERROR, e);
                    }
                });
                ui.end_row();
            }
        });
        ui.weak("Format : Ctrl+Alt+T, Shift+Super+F2…");
    }
}

impl eframe::App for SettingsApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let hotkeys_ok = hotkey_errors([
            &self.cfg.overlay.hotkey_toggle,
            &self.cfg.overlay.hotkey_region,
            &self.cfg.overlay.hotkey_quit,
        ])
        .iter()
        .all(Option::is_none);
        let langs_ok = !self.cfg.translate.source_lang.trim().is_empty()
            && !self.cfg.translate.target_lang.trim().is_empty();
        let dirty = self.dirty();

        egui::Panel::bottom("barre_du_bas").show(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.weak("Fichier :");
                ui.monospace(self.path.display().to_string());
            });
            if let Some((text, error)) = &self.status {
                ui.colored_label(if *error { ERROR } else { SUCCESS }, text);
            } else if !hotkeys_ok {
                ui.colored_label(ERROR, "Raccourci invalide : enregistrement impossible.");
            } else if !langs_ok {
                ui.colored_label(ERROR, "Langue source ou cible vide.");
            } else if dirty {
                ui.colored_label(WARNING, "Modifications non enregistrées.");
            }
            ui.horizontal(|ui| {
                let can_save = dirty && hotkeys_ok && langs_ok;
                if ui
                    .add_enabled(can_save, egui::Button::new("Enregistrer"))
                    .clicked()
                {
                    self.save();
                }
                if ui
                    .add_enabled(dirty, egui::Button::new("Annuler les modifications"))
                    .clicked()
                {
                    self.cfg = self.saved.clone();
                    self.status = None;
                }
                if ui.button("Fermer").clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.add_space(4.0);
        });

        egui::CentralPanel::default_margins().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                let before = toml::to_string(&self.cfg).ok();
                section(ui, "Traduction", true, |ui| self.translate_section(ui));
                section(ui, "Capture", true, |ui| self.capture_section(ui));
                section(ui, "OCR", false, |ui| self.ocr_section(ui));
                section(ui, "Affichage", false, |ui| self.overlay_section(ui));
                section(ui, "Raccourcis", false, |ui| self.hotkeys_section(ui));
                // Toute modification efface le message « Réglages enregistrés ».
                if toml::to_string(&self.cfg).ok() != before {
                    self.status = None;
                }
            });
        });
    }
}

fn section(ui: &mut egui::Ui, title: &str, open: bool, add: impl FnOnce(&mut egui::Ui)) {
    egui::CollapsingHeader::new(egui::RichText::new(title).strong())
        .default_open(open)
        .show(ui, add);
}

fn grid(ui: &mut egui::Ui, id: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::Grid::new(id)
        .num_columns(2)
        .spacing([12.0, 8.0])
        .show(ui, add);
}

/// Champ texte lié à une option : vide = `None`.
fn optional_text(
    ui: &mut egui::Ui,
    value: &mut Option<String>,
    hint: &str,
    width: f32,
) -> egui::Response {
    let mut text = value.clone().unwrap_or_default();
    let response = ui.add(
        egui::TextEdit::singleline(&mut text)
            .hint_text(hint.to_string())
            .desired_width(width),
    );
    if response.changed() {
        *value = Some(text).filter(|t| !t.trim().is_empty());
    }
    response
}

/// Liste des langues courantes plus saisie libre du code.
pub(crate) fn language_picker(ui: &mut egui::Ui, id: &str, code: &mut String, allow_auto: bool) {
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt(id)
            .selected_text(language_label(code))
            .width(170.0)
            .show_ui(ui, |ui| {
                if allow_auto {
                    ui.selectable_value(code, "auto".to_string(), "Détection auto");
                }
                for (c, name) in LANGUAGES {
                    ui.selectable_value(code, c.to_string(), format!("{name} ({c})"));
                }
            });
        ui.add(
            egui::TextEdit::singleline(code)
                .desired_width(60.0)
                .hint_text("code"),
        )
        .on_hover_text("Code ISO 639-1, pour une langue absente de la liste");
    });
}

fn language_label(code: &str) -> String {
    if code == "auto" {
        return "Détection auto".into();
    }
    LANGUAGES
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(c, name)| format!("{name} ({c})"))
        .unwrap_or_else(|| code.to_string())
}

fn engine_label(e: Engine) -> &'static str {
    match e {
        Engine::Libretranslate => "LibreTranslate (hors ligne)",
        Engine::Deepl => "DeepL (clé API)",
        Engine::Google => "Google Traduction (gratuit, en ligne)",
        Engine::Debug => "Debug (sans traduction)",
    }
}

fn capture_mode_label(m: CaptureMode) -> &'static str {
    match m {
        CaptureMode::Auto => "Automatique",
        CaptureMode::Exclude => "Exclu de la capture (Windows)",
        CaptureMode::Hide => "Effacé avant capture (Linux)",
    }
}

fn psm_label(psm: u8) -> String {
    match psm {
        3 => "3 : automatique".into(),
        6 => "6 : bloc de texte".into(),
        11 => "11 : texte épars".into(),
        p => format!("{p} : personnalisé"),
    }
}

fn monitor_label(m: &MonitorInfo) -> String {
    format!(
        "{} : {} — {}×{}{}",
        m.index,
        m.name,
        m.width,
        m.height,
        if m.primary { " (principal)" } else { "" }
    )
}

/// Erreur de chaque raccourci : syntaxe invalide, ou doublon d'un raccourci précédent.
fn hotkey_errors<const N: usize>(values: [&String; N]) -> [Option<String>; N] {
    let parsed: Vec<Option<HotKey>> = values.iter().map(|v| v.parse().ok()).collect();
    std::array::from_fn(|i| match parsed[i] {
        None => Some("invalide".into()),
        Some(hk) if parsed[..i].iter().flatten().any(|p| p.id() == hk.id()) => {
            Some("déjà utilisé".into())
        }
        Some(_) => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkeys_are_validated() {
        let ok = |s: &str| s.to_string();
        let [a, b, c] = hotkey_errors([&ok("Ctrl+Alt+T"), &ok("Ctrl+Alt+R"), &ok("Ctrl+Alt+Q")]);
        assert!(a.is_none() && b.is_none() && c.is_none());
        let [a, b, c] =
            hotkey_errors([&ok("Ctrl+Alt+T"), &ok("pas une touche"), &ok("ctrl+alt+t")]);
        assert!(a.is_none());
        assert_eq!(b.as_deref(), Some("invalide"));
        assert_eq!(c.as_deref(), Some("déjà utilisé"));
    }

    #[test]
    fn language_labels() {
        assert_eq!(language_label("auto"), "Détection auto");
        assert_eq!(language_label("ja"), "Japonais (ja)");
        assert_eq!(language_label("eo"), "eo");
    }
}
