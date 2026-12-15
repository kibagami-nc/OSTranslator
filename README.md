# OSTranslator

Traduit en direct le texte affiché à l'écran. Une fenêtre transparente, toujours au premier plan et qui laisse passer les clics, affiche la traduction par-dessus le texte d'origine.

Écrit en Rust, fonctionne sous **Linux** (X11, et Wayland via XWayland) et **Windows 10/11**.

## Fonctionnement

1. **Capture** de l'écran (`xcap`), une fois par seconde par défaut.
2. **Détection de changement** sur une grille de luminance : rien n'est relancé si l'écran n'a pas bougé.
3. **OCR** avec Tesseract : blocs de texte et leurs positions.
4. **Traduction** (DeepL ou LibreTranslate), avec cache.
5. **Overlay** (`egui`) : chaque traduction est dessinée à l'emplacement du texte d'origine.

- Le fond de chaque traduction reprend la couleur autour du texte d'origine, avec un texte noir ou blanc selon le contraste.
- **Windows** : l'overlay est exclu des captures par l'OS (`WDA_EXCLUDEFROMCAPTURE`). Il reste visible en permanence et l'OCR ne relit jamais sa propre traduction.
- **Linux** : aucun équivalent standard. L'overlay s'efface pendant ~120 ms avant chaque capture (mode `hide`).

## Prérequis

### Tesseract (les deux OS)

| OS | Installation |
|---|---|
| Debian/Ubuntu | `sudo apt install tesseract-ocr tesseract-ocr-eng` (+ `tesseract-ocr-fra`, `-chi-sim`, `-jpn`...) |
| Arch | `sudo pacman -S tesseract tesseract-data-eng` |
| Fedora | `sudo dnf install tesseract tesseract-langpack-eng` |
| Windows | Installeur [UB Mannheim](https://github.com/UB-Mannheim/tesseract/wiki), cocher les langues voulues, puis ajouter `C:\Program Files\Tesseract-OCR` au `PATH` (ou renseigner `ocr.tesseract_path`) |

Vérifier avec `tesseract --list-langs`.

### Moteur de traduction

- **DeepL** (par défaut) : clé API gratuite sur deepl.com (500 000 caractères/mois). Les clés gratuites finissent par `:fx`.
- **LibreTranslate** : auto-hébergeable, par exemple `docker run -p 5000:5000 libretranslate/libretranslate`.
- **debug** : ne traduit pas, préfixe le texte avec `[fr]`. Pour tester sans clé.

### Compilation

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

## Utilisation

```sh
# Crée la config (~/.config/ostranslator/config.toml ou %APPDATA%\ostranslator\config.toml)
ostranslator --init-config

# Lance l'overlay sur l'écran principal
DEEPL_API_KEY=xxx:fx ostranslator --target fr

# Autres options
ostranslator --list-monitors              # liste les écrans
ostranslator --monitor 1 --source ja      # écran 1, texte japonais
ostranslator --once --engine debug        # une capture, résultat dans le terminal
ostranslator --image capture.png          # traite une image (debug OCR)
```

Raccourcis globaux (configurables) :

| Raccourci | Action |
|---|---|
| `Ctrl+Alt+T` | pause / reprise |
| `Ctrl+Alt+Q` | quitter |

Logs détaillés : `RUST_LOG=ostranslator=debug`.

## Configuration

Voir [`config.example.toml`](config.example.toml). Réglages utiles :

- `ocr.languages` : langues Tesseract du texte source (`eng`, `jpn`, `chi_sim`, `eng+fra`...). Par défaut, déduit de `translate.source_lang`.
- `ocr.psm = 11` : meilleur pour les interfaces et les jeux (texte épars).
- `ocr.upscale = 2.0` : aide pour le petit texte, au prix de plus de CPU.
- `capture.interval_ms` : fréquence de capture (1000 par défaut).
- `capture.mode` : `auto`, `exclude` (Windows) ou `hide`.

## Limitations connues

- **Wayland** : l'overlay passe par XWayland (`overlay.force_x11 = true`), car Wayland natif ne permet ni de positionner une fenêtre ni de la garder au premier plan. La capture passe par le portail de capture d'écran (GNOME/KDE peuvent demander une autorisation) et elle est plus lente. Une session X11 donne de meilleurs résultats.
- **Linux X11** : la transparence demande un compositeur (actif par défaut sur GNOME, KDE, XFCE avec compositing activé, ou picom).
- **Raccourcis globaux sous Wayland** : ils ne fonctionnent que si une fenêtre XWayland a le focus. Sinon, quitter avec `Ctrl+C` dans le terminal.
- **Jeux** : les jeux en plein écran exclusif passent au-dessus de l'overlay. Utiliser le mode fenêtré sans bordure. Certains anti-cheats bloquent la capture.
- **Qualité OCR** : les polices stylisées et le texte sur fond chargé sont mal reconnus par Tesseract.

## Licence

Apache 2.0
