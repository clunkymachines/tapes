# Tapes

Tapes enregistre le micro et la sortie système sur deux pistes et transcrit l’audio localement. La première CLI est utilisable sur Fedora pour enregistrer un appel, arrêter depuis un autre terminal et produire une transcription.

## Compiler sur Fedora

Le projet a été testé sur Fedora Workstation 45 x86-64 avec Rust et Cargo 1.100. Depuis la racine du dépôt, installer les dépendances de compilation et construire la CLI et son processus d’inférence. Le premier build de l’inférence peut prendre plusieurs minutes.

```sh
sudo dnf install gcc gcc-c++ glibc-devel pkgconf-pkg-config clang clang-libs pipewire-devel
cargo build --locked --release --bin tapes
cargo build --locked --release --manifest-path spikes/inference/Cargo.toml
```

La capture utilise PipeWire et WirePlumber dans la session de bureau. FFmpeg est requis pour la transcription et `curl` pour télécharger les modèles avec `tapes init`. Fedora fournit `ffmpeg-free` si FFmpeg manque. Le test Vulkan sur Radeon utilise `vulkan-loader` et `mesa-vulkan-drivers`. [PipeWire](https://packages.fedoraproject.org/pkgs/pipewire/), [FFmpeg](https://packages.fedoraproject.org/pkgs/ffmpeg/ffmpeg-free/), [Pilotes Vulkan Mesa](https://packages.fedoraproject.org/pkgs/mesa/mesa-vulkan-drivers/)

## Enregistrer un premier appel

```sh
./target/release/tapes doctor
./target/release/tapes devices
./target/release/tapes record "Essai" --record-only
```

Arrêter avec **Ctrl+C** ou lancer depuis un second terminal dans le même dépôt.

```sh
./target/release/tapes status
./target/release/tapes stop
```

La commande affiche le chemin de la session sous `~/Meetings/`. Écouter `microphone.wav` et `system.wav` pour vérifier les deux pistes. `--output CHEMIN` change le dossier parent. `--mic NOM_DU_NŒUD` et `--sink NOM_DU_NŒUD` sélectionnent les nœuds affichés par `devices`. `--mic-only` enregistre uniquement le micro et `--seconds 10` programme l’arrêt après dix secondes de capture.

Le moniteur enregistre tout l’audio envoyé à la sortie sélectionnée. Prévenir les participants avant d’enregistrer un appel. Les fichiers PCM et leurs horodatages sont conservés dans `raw/`. Après un arrêt brutal, `./target/release/tapes recover "CHEMIN_DE_LA_SESSION"` reconstruit les WAV à partir des données disponibles. `./target/release/tapes sessions` liste les enregistrements.

## Transcrire la session

```sh
./target/release/tapes init
./target/release/tapes transcribe "CHEMIN_DE_LA_SESSION" --offline
```

`init` vérifie les poids déjà présents ou télécharge les fichiers manquants de Parakeet TDT FP32, environ 2,55 Go, puis vérifie leurs SHA-256. Dans ce dépôt, la CLI réutilise les poids de `.m0/models/` si le modèle XDG est absent. `init --offline` vérifie les poids locaux. La transcription écrit `transcript.md`, `transcript.json` et `transcript.srt` dans la session. `record` lance ce traitement à l’arrêt si `--record-only` est omis. En cas de modèle absent, la session audio reste disponible.

Le profil `auto` utilise le CPU pour ce premier essai. Ajouter `--backend vulkan` à `transcribe` ou `record` pour utiliser le Radeon. Pour réessayer une session déjà transcrite, ajouter `--force`. Un fichier audio local peut aussi être passé directement à `transcribe`, avec `--output DOSSIER` pour choisir la destination.

La CLI utilise une sortie terminal simple et un worker d’inférence séparé. Les WAV s’alignent sur une estimation issue des callbacks PipeWire. La mesure de dérive sur un appel long reste ouverte. La transcription traite les deux pistes séparément et regroupe les voix distantes sous `Remote`. La diarisation reste disponible dans le prototype d’inférence.

## Essais par composant

Pour compiler les deux utilitaires autonomes de capture et de télémétrie, utiliser les commandes suivantes. Le worker `spike-inference` a été compilé avec la CLI dans la section précédente.

```sh
cargo build --locked --no-default-features --bin spike-telemetry
cargo build --locked --manifest-path spikes/audio/Cargo.toml
```

### Lancer la télémétrie

```sh
target/debug/spike-telemetry --samples 3
```

La sortie contient une ligne JSON par seconde. Ajouter `--pid 1234` pour observer un processus précis.

### Enregistrer deux pistes avec le prototype

```sh
spikes/audio/target/debug/spike-audio devices
mkdir -p .m0
spikes/audio/target/debug/spike-audio record \
  --output-dir ".m0/capture-$(date +%Y%m%d-%H%M%S)" --seconds 10
```

`devices` liste les nœuds et leurs noms. `record` utilise les périphériques par défaut. Les options `--mic NOM_DU_NŒUD` et `--sink NOM_DU_NŒUD` permettent de les choisir. Le répertoire de sortie doit être nouveau. Sans `--seconds`, arrêter avec Ctrl+C.

Le prototype enregistre le micro et tout l’audio qui passe par la sortie sélectionnée. Prévenir les participants avant d’enregistrer un appel. Le dossier contient `microphone.f32le` et `system.f32le`, un fichier PCM brut par piste, ainsi qu’un CSV par piste avec le format et les horodatages. Pour essayer la capture sans utiliser le micro physique, suivre le [test sur un graphe PipeWire privé](spikes/audio/README.md#reproduce-the-synthetic-capture).

### Transcrire avec le prototype

#### Préparer le modèle Parakeet TDT

Les poids FP32 font environ 2,55 Go. Cette étape les télécharge et vérifie leur intégrité dans `.m0/`, ignoré par Git. Une fois les poids présents, la transcription se fait hors ligne. [Export épinglé à la révision 2668493](https://huggingface.co/altunenes/parakeet-rs/tree/26684938ff242cb4f7a65fad712476c6015a4477/parakeet-tdt-0.6b-v3)

```sh
(
  set -e
  model=.m0/models/parakeet-tdt-0.6b-v3
  source_url=https://huggingface.co/altunenes/parakeet-rs/resolve/26684938ff242cb4f7a65fad712476c6015a4477/parakeet-tdt-0.6b-v3
  mkdir -p "$model"
  for file in encoder-model.onnx encoder-model.onnx.data decoder_joint-model.onnx vocab.txt; do
    if [ ! -f "$model/$file" ]; then
      curl --fail --location --retry 2 --continue-at - \
        --output "$model/$file.part" "$source_url/$file"
      mv "$model/$file.part" "$model/$file"
    fi
  done
  cd "$model"
  sha256sum --check <<'SHA256'
8f72233edd8175da74950bbcec59f4fe8405455f6e038cdb2e530c54ab0d46ed  encoder-model.onnx
40c1f3a0455a376fe906eb6caab976231bf0420df1e4e70929b11fba1410ccbc  encoder-model.onnx.data
9ce45c12b84c88366e259d51701eb6061bb40a8f3caee486fb7c3fe52ac131ac  decoder_joint-model.onnx
d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d  vocab.txt
SHA256
)
```

#### Essayer le CPU et le Radeon

Remplacer `audio.wav` par le chemin d’un fichier local. Le prototype accepte un WAV mono à 16 kHz, en PCM 16 bits ou en float 32 bits. FFmpeg permet de convertir un autre format. Sur Fedora, le binaire est fourni par `ffmpeg-free`.

```sh
ffmpeg -i audio.wav -ac 1 -ar 16000 -c:a pcm_s16le .m0/audio-16k.wav

RAYON_NUM_THREADS=4 spikes/inference/target/release/spike-inference asr cpu \
  .m0/models/parakeet-tdt-0.6b-v3 .m0/audio-16k.wav --runs 1
```

Pour le Radeon intégré du Framework sous Fedora x86-64, utiliser l’ICD Radeon et l’index du GPU intégré. Le premier passage Vulkan peut prendre plus de temps que les suivants.

```sh
VK_DRIVER_FILES=/usr/share/vulkan/icd.d/radeon_icd.x86_64.json \
CUBECL_WGPU_DEFAULT_DEVICE='IntegratedGpu(0)' \
  spikes/inference/target/release/spike-inference asr vulkan \
  .m0/models/parakeet-tdt-0.6b-v3 .m0/audio-16k.wav --runs 1
```

Les deux commandes écrivent du JSON avec le texte, les horodatages et les mesures. `--runs 1` lance un échauffement suivi d’un passage chronométré. Ajouter `> .m0/transcript.json` pour conserver le résultat. Si Vulkan échoue, relancer la commande CPU.

Pour tester la diarisation séparément, télécharger `nemotron3_diar_v3.onnx` depuis la même révision, vérifier le SHA-256 indiqué dans le rapport, puis passer le chemin du fichier à `spike-inference diarization cpu MODELE.onnx AUDIO.wav --runs 1`. [Poids Sortformer](https://huggingface.co/altunenes/parakeet-rs/tree/26684938ff242cb4f7a65fad712476c6015a4477/nemotron-3-diarization), [Rapport M0](docs/m0.md)

## Aller plus loin

- [Spécification de Tapes](spec/tapes-spec.md)
- [Plan d’implémentation](spec/tapes-implementation-plan.md)
- [Mesures et procédures M0](docs/m0.md)
