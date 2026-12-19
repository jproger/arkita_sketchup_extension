# Extension SketchUp pour Arkita / SketchUp extension for Arkita

![Icône de l’extension / Extension icon](assets/sketchup-icon.webp)

![Modèle architectural et vue filaire / Architectural model and wireframe](assets/sketchup-preview.webp)

## Français

Cette extension Windows x64 permet à Arkita d’importer des modèles SketchUp `.skp` et d’exporter des copies aux formats SketchUp 2017, 2019, 2020 et récent. Elle s’exécute dans un processus séparé. SketchUp est une marque de Trimble Inc.

L’import accepte des fichiers jusqu’à 512 Mio ; les limites de mémoire et de conversion restent applicables aux modèles complexes.

### Compiler et tester

Avec Rust 1.100.0 et les outils de compilation Visual C++ x64 disponibles dans le terminal, exécuter `cargo test --locked` puis `cargo build --locked --release`.

### Installer

1. Copier `target/release/archita-skp-local-bridge.exe` et `arkita-sketchup-extension.json` dans le même dossier.
2. Créer la variable d’environnement utilisateur `ARCHITA_LOCAL_SKP_BRIDGE` avec le chemin absolu de l’exécutable, puis redémarrer Arkita depuis une session Windows ayant pris en compte ce changement.
3. Dans **Plan**, le filtre SketchUp apparaît dans **Ouvrir** et **Importer**. **Exporter** propose les formats SketchUp annoncés par l’extension. Le descripteur est lu par les versions d’Arkita qui prennent en charge le protocole de déclaration des formats. Le collage depuis SketchUp et la copie vers SketchUp utilisent le convertisseur sur ces mêmes versions.

Depuis la version 0.1.8, l’import et le collage transmettent les dictionnaires d’attributs des composants dynamiques, y compris les formules, valeurs et listes de choix, aux versions compatibles d’Arkita.

L’import et l’export ne couvrent pas tous les éléments d’un fichier SketchUp. Conserver le fichier d’origine pour les échanges.

Pour le collage de matériaux texturés, l’hôte peut demander `read-clipboard-v3`.
La réponse `archita-skp-view-v3` ajoute aux matériaux les images PNG ou JPEG
encodées en base64, les dimensions en mètres et les paramètres de colorisation.
Chaque face texturée peut ajouter un tableau de coordonnées UV par côté,
dans l’ordre des sommets du contour puis des trous. Le convertisseur prend en
charge les placements affines. Les commandes historiques restent en version 2.
Un hôte qui prend en charge les contours plus détaillés peut demander
`read-clipboard-v4` pour conserver jusqu’à 512 sommets par face, trous compris.
La réponse `archita-skp-view-v4` garde la même structure de matériaux et de
coordonnées UV que la version 3.

## English

This Windows x64 extension lets Arkita import SketchUp `.skp` models and export copies in SketchUp 2017, 2019, 2020 and modern formats. It runs in a separate process. SketchUp is a trademark of Trimble Inc.

Import accepts files up to 512 MiB; memory and conversion limits still apply to complex models.

### Build and test

With Rust 1.100.0 and the x64 Visual C++ build tools available in your terminal, run `cargo test --locked` and `cargo build --locked --release`.

### Install

1. Copy `target/release/archita-skp-local-bridge.exe` and `arkita-sketchup-extension.json` to the same folder.
2. Set the user environment variable `ARCHITA_LOCAL_SKP_BRIDGE` to the executable’s absolute path, then restart Arkita from a Windows session that has picked up the change.
3. In the **Drawing** menu, the SketchUp filter appears in **Open** and **Import**. **Export** lists the SketchUp formats declared by the extension. Arkita versions that implement the format declaration protocol read the descriptor. On those versions, the converter also handles pasting from SketchUp and copying to SketchUp.

Starting with version 0.1.8, file import and clipboard paste also transmit dynamic component attribute dictionaries, including formulas, values and choice lists, to compatible Arkita versions.

Some SketchUp features are outside the import and export coverage. Keep the original file when exchanging models.

For textured clipboard data, the host can request `read-clipboard-v3`.
The `archita-skp-view-v3` response adds base64 PNG or JPEG images, dimensions
in metres, and colorization parameters to materials. Each textured face can
include a UV array per side, ordered by the outer boundary and then its holes.
The converter supports affine mappings. Existing commands retain version 2.
Hosts that support more detailed boundaries can request `read-clipboard-v4`
to retain up to 512 vertices per face, including holes. The
`archita-skp-view-v4` response uses the same material and UV structure as v3.

## Licence / License

- [GPL-3.0-only](LICENSE)
- [Skpwright](https://github.com/hew3d/skpwright), GPL-3.0-only
- Les versions exactes des dépendances sont dans `Cargo.lock`. Exact dependency versions are listed in `Cargo.lock`.

## Préparation de la soumission / Submission preparation

Le fichier `manifest.json` décrit la soumission du code source. Le profil Cargo
utilise Rust 1.100.0, les outils Visual C++ x64 et les dépendances de `Cargo.lock`
préchargées dans le cache Cargo. `scripts/build.ps1` produit le connecteur
Windows x64 sous `out/`. `scripts/test.ps1` exécute la suite Rust dans la
même configuration. Les deux scripts utilisent Cargo hors ligne.

L’installation reste celle d’un connecteur exécuté dans un processus séparé.
Le parcours catalogue doit prendre en charge cet exécutable pour que le
manifeste puisse être accepté et que la compilation soit suivie de la signature.

The `manifest.json` describes the source submission. The Cargo profile uses
Rust 1.100.0, x64 Visual C++ tools, and the dependencies in `Cargo.lock`
preloaded in the Cargo cache. `scripts/build.ps1` builds the Windows x64 bridge
under `out/`. `scripts/test.ps1` runs the Rust test suite in the same
configuration. Both scripts run Cargo offline.

The bridge runs in a separate process. The catalogue pipeline needs support for
this executable before it can accept the manifest, build the source and sign
the resulting binary.

### Progression de la conversion / Conversion progress

Le résultat de la conversion reste sur `stdout`. Le connecteur écrit sur
`stderr` une ligne ASCII par événement, terminée par un saut de ligne.

```text
arkita-progress-v1 read
arkita-progress-v1 convert
arkita-progress-v1 convert 45
arkita-progress-v1 write
```

Le pourcentage de `convert` est facultatif. Il exprime le travail de conversion
mesuré et doit progresser de 0 à 100. Arkita choisit les libellés, affiche une
barre indéterminée quand la mesure manque et peut arrêter le processus à la
demande de l’utilisateur. Les autres lignes de `stderr` sont des diagnostics.
Elles commencent par `arkita-diagnostic-v1`, sont bornées et les caractères de contrôle sont échappés.

The result stays on `stdout`. The bridge writes one newline-terminated ASCII
line per progress event to `stderr`. The optional `convert` percentage tracks
measured work from 0 to 100. Arkita chooses the visible labels, uses an
indeterminate bar when measurements are unavailable and can stop the process
if the user cancels. Other lines on `stderr` are diagnostics.
They start with `arkita-diagnostic-v1`, have a bounded length, and escape control characters.

### Limites de conversion / Conversion limits

Sous Windows, le connecteur applique au démarrage un plafond de 512 Mio de mémoire engagée et de 60 secondes de temps CPU en mode utilisateur. Il s’arrête si Windows refuse ces limites. Avant l’ouverture d’un fichier SketchUp au format ZIP, il vérifie un maximum de 4 096 entrées, 64 Mio par entrée et 128 Mio décompressés au total. Les données compressées conservées sont limitées à 32 Mio.

On Windows, the bridge applies a 512 MiB committed-memory limit and a 60-second user-mode CPU limit at startup. It exits if Windows cannot apply the limits. Before opening a ZIP-based SketchUp file, the bridge checks a maximum of 4,096 entries, 64 MiB per entry, and 128 MiB of total expanded data. Retained compressed data is limited to 32 MiB.

Le parseur SketchUp 0.6.0 est inclus avec sa licence GPL. L’adaptation locale
plafonne les images à 2 Mio chacune et à 8 Mio par passe de lecture, avant de
copier ou de décompresser leurs octets. Les références à une même image de
matériau partagent le tampon. Les vues JSON et les exports SKP sont plafonnés
à 16 Mio pendant l’écriture, en comptant l’en-tête du presse-papiers.

The GPL-licensed SketchUp parser is vendored at version 0.6.0. The local patch
caps images at 2 MiB each and 8 MiB per parser pass before copying or
decompressing their bytes. References to the same material image share a
buffer. Converted JSON views and SKP exports are limited to 16 MiB during
serialization, including the clipboard header.
