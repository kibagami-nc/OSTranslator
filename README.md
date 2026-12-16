# OSTranslator

Traduit en direct le texte affiché à l'écran. Une fenêtre transparente, toujours au premier plan et qui laisse passer les clics, affiche la traduction par-dessus le texte d'origine.

Écrit en Rust, fonctionne sous **Linux** (X11, et Wayland via XWayland) et **Windows 10/11**.

## Installation

Les installeurs sont publiés sur la page [Releases](https://github.com/kibagami-nc/OSTranslator/releases/latest).

### Windows 10/11 (64 bits)

1. Télécharger `OSTranslator-<version>-windows-x64-setup.exe` et le lancer. Windows SmartScreen peut avertir que l'éditeur est inconnu : « Informations complémentaires » puis « Exécuter quand même ».
2. Tesseract OCR est **inclus** (anglais, français, allemand, espagnol, italien, portugais, russe, japonais, chinois simplifié et traditionnel, coréen) : rien d'autre à installer pour l'OCR.
3. Pour la traduction hors ligne, lancer une fois **Menu Démarrer > OSTranslator > Installer la traduction hors ligne (LibreTranslate)** (Python 3.8 à 3.13 requis, voir [python.org](https://www.python.org/downloads/windows/)). Sans rien installer, Google Traduction (`engine = "google"`, en ligne) ou DeepL fonctionnent aussi (voir [Moteur de traduction](#moteur-de-traduction)).
4. Lancer **OSTranslator** depuis le menu Démarrer. L'option « Ajouter au PATH » de l'installeur permet aussi de taper `ostranslator ...` dans un terminal.

Sans installation : `OSTranslator-<version>-windows-x64-portable.zip`, à décompresser n'importe où (Tesseract inclus dans le sous-dossier `tesseract`).

La désinstallation (Paramètres > Applications) garde la configuration et LibreTranslate, dans `%APPDATA%\ostranslator` et `%LOCALAPPDATA%\ostranslator`.

### Linux

**Debian 13, Ubuntu 24.04 et dérivées (Mint 22, Pop!_OS 24.04...)** : paquet `.deb`, qui installe aussi Tesseract depuis les dépôts.

```sh
sudo apt install ./ostranslator_<version>_amd64.deb
sudo apt install tesseract-ocr-fra   # autres langues source au besoin : -jpn, -chi-sim, -kor...
```

**Autres distributions** : AppImage, avec Tesseract et les mêmes langues que sous Windows intégrés. Demande une distribution récente (glibc 2.39 ou plus : Ubuntu 24.04, Debian 13, Fedora 40, Arch...).

```sh
chmod +x OSTranslator-<version>-x86_64.AppImage
./OSTranslator-<version>-x86_64.AppImage --target fr
```

Si l'AppImage refuse de démarrer faute de FUSE : `sudo apt install libfuse2` (ou `--appimage-extract-and-run`).

Une archive `ostranslator-<version>-linux-x86_64.tar.gz` contient aussi le binaire seul (Tesseract à installer, voir [Prérequis](#prérequis)).

Dans tous les cas, `ostranslator --install-libretranslate` installe la traduction hors ligne (une seule fois).

Chaque release fournit `SHA256SUMS.txt` pour vérifier les téléchargements (`sha256sum -c SHA256SUMS.txt --ignore-missing`).

## Fonctionnement

Mode direct (par défaut, `capture.live = true`) :

1. **Capture continue** de l'écran (`xcap`) à 15 images/s (`capture.fps`). Sous Windows, via l'enregistreur DXGI, qui ne livre une image que lorsque l'écran change.
2. **Suivi** : chaque image est réduite en niveaux de gris (≈ 3 ms en 1080p). Les traductions affichées sont recalées sur leur texte d'origine à chaque image, ce qui leur permet de suivre un défilement ou une fenêtre déplacée sans attendre l'OCR. Une traduction dont le texte a changé ou disparu est retirée tout de suite.
3. **Zones modifiées** : l'image est comparée à la dernière image lue. Seules les zones qui ont changé sont relues, élargies aux paragraphes qu'elles touchent.
4. **OCR** avec Tesseract, lancé dès que l'écran est immobile depuis `settle_ms` (150 ms), ou au plus tard après `max_wait_ms` s'il bouge sans arrêt. Les zones sont lues en parallèle par plusieurs processus Tesseract (`ocr.threads`) ; une grande zone (l'écran entier à la première passe) est découpée en bandes horizontales entre les lignes de texte, lues elles aussi en parallèle.
5. **Traduction** (LibreTranslate, Google Traduction ou DeepL) en un seul lot, avec cache : un texte déjà vu s'affiche sans appel réseau, même lors d'une session précédente (cache sur disque, `translate.persistent_cache`).
6. **Overlay** (`egui`) : chaque traduction est dessinée à l'emplacement du texte d'origine, avec un léger glissement quand elle bouge et un fondu quand elle apparaît ou disparaît (`overlay.animate`).

`capture.live = false` revient à l'ancien fonctionnement : une passe complète toutes les `interval_ms`.

- Le fond de chaque traduction reprend la couleur autour du texte d'origine, avec un texte noir ou blanc selon le contraste.
- **Windows** : l'overlay est exclu des captures par l'OS (`WDA_EXCLUDEFROMCAPTURE`). Il reste visible en permanence et l'OCR ne relit jamais sa propre traduction.
- **Linux** : aucun équivalent standard (mode `hide`). Les captures continues contiennent donc l'overlay : les zones qu'il couvre sont ignorées pour détecter les changements, et l'overlay ne s'efface (~120 ms) que pour l'image envoyée à l'OCR, plus une relecture toutes les `hide_refresh_ms` (2,5 s) de ce qui est caché sous les traductions, espacée jusqu'à 20 s tant que rien ne change. Le suivi image par image n'est pas possible dans ce mode : après un défilement, les traductions se replacent à la relecture suivante.

## Prérequis

### Tesseract (les deux OS)

Déjà inclus dans l'installeur Windows, l'archive portable et l'AppImage, et installé avec le paquet `.deb`. À installer soi-même seulement pour l'archive `tar.gz` ou une compilation depuis les sources. OSTranslator cherche d'abord un Tesseract livré à côté de son exécutable, puis (sous Windows) dans `C:\Program Files\Tesseract-OCR`, puis dans le `PATH`.

| OS | Installation |
|---|---|
| Debian/Ubuntu | `sudo apt install tesseract-ocr tesseract-ocr-eng` (+ `tesseract-ocr-fra`, `-chi-sim`, `-jpn`...) |
| Arch | `sudo pacman -S tesseract tesseract-data-eng` |
| Fedora | `sudo dnf install tesseract tesseract-langpack-eng` |
| Windows | Installeur [UB Mannheim](https://github.com/UB-Mannheim/tesseract/wiki), cocher les langues voulues. Détecté automatiquement dans `C:\Program Files\Tesseract-OCR`, sinon renseigner `ocr.tesseract_path` |

Vérifier avec `tesseract --list-langs`.

### Moteur de traduction

- **LibreTranslate local** (par défaut) : hors ligne, gratuit, sans compte. OSTranslator lance un serveur LibreTranslate sur ton PC au démarrage et l'arrête à la fermeture. Installation, une seule fois (Python 3.8 à 3.13 requis) :

  ```sh
  ostranslator --install-libretranslate
  ```

  Il s'installe dans un environnement Python dédié (`~/.local/share/ostranslator/libretranslate` sous Linux, `%LOCALAPPDATA%\ostranslator\libretranslate` sous Windows). Au premier lancement, il télécharge les modèles des langues source et cible (connexion internet nécessaire, une à quelques minutes) ; ensuite tout fonctionne hors ligne. Avec `source_lang = "auto"`, seul l'anglais est chargé comme source : régler `translate.server_languages` (ex. `"en,ja,fr"`) pour en ajouter. Journal du serveur : `libretranslate.log` dans le même dossier de données. Un serveur LibreTranslate déjà lancé sur le port 5000 est réutilisé tel quel. `translate.url` vers un serveur distant désactive le serveur local.
- **Google Traduction** (`engine = "google"`) : gratuit, sans compte ni installation, bien meilleur que LibreTranslate, mais en ligne. Passe par le point d'accès public de Google (celui des extensions de navigateur), non officiel : il peut être limité en cas d'usage très intensif.
- **DeepL** : meilleure qualité, clé API gratuite sur deepl.com (500 000 caractères/mois). Les clés gratuites finissent par `:fx`.
- **debug** : ne traduit pas, préfixe le texte avec `[fr]`. Pour tester sans clé.

### Compilation depuis les sources

Rust stable (édition 2024).

- **Windows** : rien de plus que Rust + MSVC (Visual Studio Build Tools).
- **Linux** (Debian/Ubuntu) :
  ```sh
  sudo apt install pkg-config libclang-dev libpipewire-0.3-dev libdbus-1-dev \
    libxcb1-dev libxkbcommon-dev libwayland-dev libegl-dev libgbm-dev libdrm-dev
  ```

```sh
cargo build --release
```

Empaquetage local : `cargo deb` (paquet `.deb`, outil [cargo-deb](https://crates.io/crates/cargo-deb)), `packaging/linux/build-appimage.sh [version] [langues...]` (AppImage) et `packaging/windows/ostranslator.nsi` (installeur NSIS). Le workflow `Release` construit tout à chaque tag `vX.Y.Z` et publie la release.

## Utilisation

```sh
# Crée la config (~/.config/ostranslator/config.toml ou %APPDATA%\ostranslator\config.toml)
ostranslator --init-config

# Lance l'overlay sur l'écran principal
DEEPL_API_KEY=xxx:fx ostranslator --target fr

# Autres options
ostranslator --settings                   # fenêtre de réglages
ostranslator --list-monitors              # liste les écrans
ostranslator --monitor 1 --source ja      # écran 1, texte japonais
ostranslator --region 0,800,1920,280      # seulement une bande de l'écran (sous-titres)
ostranslator --once --engine debug        # une capture, résultat dans le terminal
ostranslator --image capture.png          # traite une image (debug OCR)
ostranslator --replay captures/ -e debug  # rejoue des images dans le moteur du mode direct
```

`--replay` fait passer une suite d'images (fichiers, ou dossier lu dans l'ordre alphabétique) dans le moteur du mode direct, sans écran ni overlay, et écrit chaque mise à jour : suivi (`suivi`) et relectures OCR (`ocr`, avec les zones relues). Utile pour comprendre un comportement ou le reproduire.

### Menu de lancement

Au lancement, une petite fenêtre demande la langue du texte (ou détection automatique) et la langue de traduction, puis « Lancer la traduction » (Entrée). Le choix est enregistré dans la configuration. Pour lancer directement : décoche « Afficher ce menu à chaque lancement » (ou `ask_at_start = false` dans `[translate]`), ou passe `--source` / `--target`.

### La loupe

En mode direct, OSTranslator s'ouvre en **loupe** : un cadre transparent, toujours au premier plan, qui ne traduit que ce qu'il y a dessous. Déplace-le par sa barre, agrandis-le par ses bords ou ses coins. L'intérieur laisse passer les clics vers l'application en dessous. La barre a un bouton pause/reprise et un bouton pour quitter, et affiche les messages. La loupe retient sa place d'un lancement à l'autre ; à la première ouverture, elle se place en bas de l'écran, là où s'affichent les sous-titres et les dialogues.

Pour traduire tout l'écran comme avant : `loupe = false` dans `[overlay]`. Sous Wayland natif (`force_x11 = false`), une fenêtre ne connaît pas sa position : la loupe est alors remplacée par la couche plein écran.

Raccourcis globaux (configurables) :

| Raccourci | Action |
|---|---|
| `Ctrl+Alt+T` | pause / reprise |
| `Ctrl+Alt+R` | sans la loupe : choisir la zone à traduire à la souris (glisser ; clic simple = tout l'écran ; clic droit = annuler) |
| `Ctrl+Alt+Q` | quitter |

Logs détaillés : `RUST_LOG=ostranslator=debug`.

## Icône et réglages

Pendant la traduction, une icône dans la barre système donne accès à : « Traduction active » (pause/reprise, aussi au clic gauche sur l'icône), « Choisir la zone à traduire », « Réglages… » et « Quitter ». Sous Linux, elle utilise le protocole StatusNotifierItem : KDE, XFCE, Cinnamon et GNOME avec l'extension AppIndicator (présente par défaut sur Ubuntu) l'affichent. Sans barre compatible, l'application fonctionne normalement avec les raccourcis.

`ostranslator --settings` (ou « Réglages… » dans l'icône) ouvre une fenêtre de réglages (traduction, capture, OCR, affichage, raccourcis) qui édite le fichier de configuration (`--config` pour en choisir un autre). L'enregistrement conserve les commentaires du fichier ; s'il n'existe pas encore, il est créé à partir de la config exemple. Les raccourcis invalides sont signalés en rouge et bloquent l'enregistrement. Ouverte depuis l'icône, l'overlay redémarre à la fermeture de la fenêtre si des réglages ont été enregistrés ; lancée à la main, les changements s'appliquent au prochain lancement.

## Configuration

Voir [`config.example.toml`](config.example.toml). Réglages utiles :

- `ocr.languages` : langues Tesseract du texte source (`eng`, `jpn`, `chi_sim`, `eng+fra`...). Par défaut, déduit de `translate.source_lang` ; avec `source_lang = "auto"`, la langue est détectée d'après le texte lu et l'OCR passe au modèle correspondant s'il est installé (ex. `tesseract-ocr-fra` pour le français : accents corrects).
- `ocr.psm = 11` : meilleur pour les interfaces et les jeux (texte épars).
- `ocr.upscale` : `0` (par défaut) choisit l'agrandissement d'après la taille du texte déjà lu ; `2.0` force un agrandissement fixe.
- `capture.region` (ou `--region X,Y,L,H`) : ne traduit qu'une partie de l'écran, en pixels relatifs à l'écran. Moins de CPU et des relectures plus rapides, idéal pour les sous-titres d'un jeu ou d'une vidéo. La zone est encadrée quelques secondes au démarrage. Mode direct uniquement.
- `capture.fps` : images par seconde du mode direct (15). 20 à 30 rend le suivi plus fluide, au prix d'un peu de CPU.
- `capture.idle_fps` : cadence réduite (4) quand l'écran est immobile depuis 2 s et que rien n'est à relire ; retour à `capture.fps` dès le premier changement. `0` = toujours `capture.fps`.
- `capture.settle_ms` / `capture.max_wait_ms` : délai d'immobilité avant relecture, et délai maximal si l'écran bouge en continu (vidéo sous-titrée : baisser `max_wait_ms`).
- `capture.track_radius` : distance maximale (pixels) qu'un texte peut parcourir d'une image à l'autre en restant suivi.
- `capture.mode` : `auto`, `exclude` (Windows) ou `hide`.
- `translate.persistent_cache` : garde les traductions sur disque (`~/.cache/ostranslator/`, `%LOCALAPPDATA%\ostranslator\`), un fichier par moteur et paire de langues. `false` pour un cache en mémoire seulement.
- `capture.live = false` et `capture.interval_ms` : ancien mode, une passe complète par intervalle.

## Limitations connues

- **Wayland** : l'overlay passe par XWayland (`overlay.force_x11 = true`), car Wayland natif ne permet ni de positionner une fenêtre ni de la garder au premier plan. Sous GNOME, la capture directe est refusée : OSTranslator passe alors par le portail de partage d'écran (PipeWire). Au premier lancement, le système demande quel écran partager : choisir l'écran entier, celui où s'affiche l'overlay. L'autorisation est mémorisée (jeton dans `~/.local/share/ostranslator/screencast_token`) et la question ne revient plus ; supprimer ce fichier pour choisir un autre écran. Si le portail refuse le jeton, la question est reposée. Une session X11 évite cette demande.
- **Linux X11** : la transparence demande un compositeur (actif par défaut sur GNOME, KDE, XFCE avec compositing activé, ou picom).
- **Raccourcis globaux sous Wayland** : ils ne fonctionnent que si une fenêtre XWayland a le focus. Sinon, quitter avec `Ctrl+C` dans le terminal.
- **Jeux** : les jeux en plein écran exclusif passent au-dessus de l'overlay. Utiliser le mode fenêtré sans bordure. Certains anti-cheats bloquent la capture.
- **Qualité OCR** : les polices stylisées et le texte sur fond chargé sont mal reconnus par Tesseract.

## Licence

Apache 2.0
