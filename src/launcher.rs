//! Menu de lancement : choix de la langue source et de la langue cible avant de
//! démarrer la traduction.
//!
//! Processus séparé (`ostranslator --launcher`), comme la fenêtre de réglages : la
//! bibliothèque de fenêtres ne peut pas créer deux boucles d'événements dans le même
//! processus, et l'overlay a besoin de la sienne. Le choix est enregistré dans le fichier
//! de configuration ; la ligne `launch` sur stdout demande au processus parent de lancer
//! la traduction. Fenêtre fermée sans valider : rien n'est écrit, le parent s'arrête.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow};
use eframe::egui;

use crate::config::{self, Config};
use crate::settings::language_picker;

/// Ouvre le menu dans un processus enfant. `Ok(true)` : l'utilisateur a lancé la traduction
/// (configuration enregistrée), `Ok(false)` : il a fermé le menu.
pub fn ask(config: Option<&Path>) -> Result<bool> {
    let exe = std::env::current_exe().context("chemin de l'exécutable")?;
    let mut cmd = Command::new(exe);
    cmd.arg("--launcher").stdout(Stdio::piped());
    if let Some(p) = config {
        cmd.arg("--config").arg(p);
    }
    let mut child = cmd.spawn().context("ouverture du menu de lancement")?;
    let launch = child
        .stdout
        .take()
        .map(|out| {
            BufReader::new(out)
                .lines()
                .map_while(Result::ok)
                .any(|l| l.trim() == "launch")
        })
        .unwrap_or(false);
    let _ = child.wait();
    Ok(launch)
}

pub fn run(path: PathBuf, cfg: Config) -> Result<()> {
    let viewport = egui::ViewportBuilder::default()
        .with_title("OSTranslator")
        .with_app_id("ostranslator-launcher")
        .with_inner_size([400.0, 250.0])
        .with_resizable(false)
        .with_icon(std::sync::Arc::new(crate::tray::window_icon()));
    let options = eframe::NativeOptions {
        viewport,
        centered: true,
        ..Default::default()
    };
    let app = Launcher {
        path,
        cfg,
        error: None,
    };
    eframe::run_native(
        "OSTranslator",
        options,
        Box::new(move |_cc| Ok(Box::new(app))),
    )
    .map_err(|e| anyhow!("menu de lancement : {e}"))
}

struct Launcher {
    path: PathBuf,
    cfg: Config,
    error: Option<String>,
}

impl Launcher {
    fn launch(&mut self, ctx: &egui::Context) {
        let t = &mut self.cfg.translate;
        t.source_lang = t.source_lang.trim().to_lowercase();
        t.target_lang = t.target_lang.trim().to_lowercase();
        match config::save(&self.path, &self.cfg) {
            Ok(()) => {
                let mut out = std::io::stdout().lock();
                let _ = writeln!(out, "launch");
                let _ = out.flush();
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Err(e) => self.error = Some(format!("Enregistrement impossible : {e:#}")),
        }
    }
}

impl eframe::App for Launcher {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        egui::CentralPanel::default_margins().show(ui, |ui| {
            ui.add_space(4.0);
            ui.heading("Traduire l'écran");
            ui.add_space(10.0);
            let t = &mut self.cfg.translate;
            egui::Grid::new("langues")
                .num_columns(2)
                .spacing([12.0, 10.0])
                .show(ui, |ui| {
                    ui.label("Langue du texte");
                    language_picker(ui, "menu_source", &mut t.source_lang, true);
                    ui.end_row();

                    ui.label("Traduire en");
                    language_picker(ui, "menu_cible", &mut t.target_lang, false);
                    ui.end_row();

                    ui.label("");
                    let can_swap = t.source_lang != "auto";
                    if ui
                        .add_enabled(can_swap, egui::Button::new("⇅  Inverser"))
                        .clicked()
                    {
                        std::mem::swap(&mut t.source_lang, &mut t.target_lang);
                    }
                    ui.end_row();
                });
            ui.add_space(8.0);
            ui.checkbox(&mut t.ask_at_start, "Afficher ce menu à chaque lancement");

            let src = t.source_lang.trim();
            let tgt = t.target_lang.trim();
            let problem = if src.is_empty() || tgt.is_empty() || tgt == "auto" {
                Some("Choisis les deux langues.")
            } else if src == tgt {
                Some("La langue du texte et la langue cible sont identiques.")
            } else {
                None
            };
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let go = ui.add_enabled(
                    problem.is_none(),
                    egui::Button::new(egui::RichText::new("Lancer la traduction").strong())
                        .min_size(egui::vec2(170.0, 30.0)),
                );
                let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                if problem.is_none() && (go.clicked() || enter) {
                    self.launch(&ctx);
                }
                if ui
                    .add(egui::Button::new("Quitter").min_size(egui::vec2(80.0, 30.0)))
                    .clicked()
                    || ui.input(|i| i.key_pressed(egui::Key::Escape))
                {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            if let Some(p) = problem {
                ui.colored_label(egui::Color32::from_rgb(230, 170, 60), p);
            }
            if let Some(e) = &self.error {
                ui.colored_label(egui::Color32::from_rgb(230, 80, 70), e);
            }
        });
    }
}
