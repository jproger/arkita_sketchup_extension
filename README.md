# Extension SketchUp pour Arkita / SketchUp extension for Arkita

## Français

Cette extension Windows x64 permet à Arkita d’importer des modèles SketchUp `.skp` et d’exporter des copies aux formats SketchUp 2017, 2019, 2020 et récent. Elle s’exécute dans un processus séparé. SketchUp est une marque de Trimble Inc.

### Compiler et tester

Avec Rust 1.100.0 et les outils de compilation Visual C++ x64 disponibles dans le terminal, exécuter `cargo test --locked` puis `cargo build --locked --release`.

### Installer

1. Copier `target/release/archita-skp-local-bridge.exe` et `arkita-sketchup-extension.json` dans le même dossier.
2. Créer la variable d’environnement utilisateur `ARCHITA_LOCAL_SKP_BRIDGE` avec le chemin absolu de l’exécutable, puis redémarrer Arkita depuis une session Windows ayant pris en compte ce changement.
3. Dans **Plan**, le filtre SketchUp apparaît dans **Ouvrir** et **Importer**. **Exporter** propose les formats SketchUp annoncés par l’extension. Le descripteur est lu par les versions d’Arkita qui prennent en charge le protocole de déclaration des formats. Le collage depuis SketchUp et la copie vers SketchUp utilisent le convertisseur sur ces mêmes versions.

L’import et l’export ne couvrent pas tous les éléments d’un fichier SketchUp. Conserver le fichier d’origine pour les échanges.

## English

This Windows x64 extension lets Arkita import SketchUp `.skp` models and export copies in SketchUp 2017, 2019, 2020 and modern formats. It runs in a separate process. SketchUp is a trademark of Trimble Inc.

### Build and test

With Rust 1.100.0 and the x64 Visual C++ build tools available in your terminal, run `cargo test --locked` and `cargo build --locked --release`.

### Install

1. Copy `target/release/archita-skp-local-bridge.exe` and `arkita-sketchup-extension.json` to the same folder.
2. Set the user environment variable `ARCHITA_LOCAL_SKP_BRIDGE` to the executable’s absolute path, then restart Arkita from a Windows session that has picked up the change.
3. In the **Drawing** menu, the SketchUp filter appears in **Open** and **Import**. **Export** lists the SketchUp formats declared by the extension. Arkita versions that implement the format declaration protocol read the descriptor. On those versions, the converter also handles pasting from SketchUp and copying to SketchUp.

Some SketchUp features are outside the import and export coverage. Keep the original file when exchanging models.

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
