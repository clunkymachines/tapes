# Moteur d’inférence local pour Tapes

Statut — décision pour le prototype de la v0.1. La validation de la distribution, du mode `auto` et de la qualité en conditions de réunion reste ouverte.

## Décision

Intégrer Parakeet TDT 0.6B v3 avec `parakeet-rs` 0.4.4 et Burn comme premier moteur ASR. CPU et wgpu/Vulkan sont disponibles dans le même exécutable. Conserver Nemotron-3 Sortformer comme candidat de diarisation derrière une interface séparée. Le choix du backend se fera indépendamment pour chaque étape.

Sur le Ryzen 7 7840U et le Radeon 780M, les deux backends ont transcrit le français et l’anglais. Sur 62,5 s de voix humaines, la médiane de trois passages après échauffement est de 10,33 s sur CPU et 3,60 s sous Vulkan. Les deux backends reproduisent les 167 mots de référence après normalisation. Vulkan a pris 4,00 s au chargement et 33,66 s au premier passage de ce lancement, contre 0,14 s et 13,36 s sur CPU. Les mesures d’un seul lancement ne fixent pas un seuil universel de bascule.

Sortformer a conservé trois identifiants stables sur neuf tours de voix humaines et n’a renvoyé aucun intervalle simultané dans le mélange utilisé. L’évaluation du chevauchement sur une fixture annotée au niveau parole et la qualité sur une réunion restent des critères de validation du candidat. [Détails des mesures et des fixtures](../m0.md)

## Conséquences pour l’implémentation

- Utiliser le CPU comme profil sûr avant le premier benchmark. Choisir Vulkan quand un profil validé sur la machine montre un bénéfice, en tenant compte du coût de démarrage et de la taille de l’entrée. Les mesures du pipeline complet détermineront les seuils.
- Exécuter chaque étape d’inférence dans un processus du même binaire avec une échéance de démarrage et une surveillance de progression. Un essai sans ICD Vulkan a été interrompu par le watchdog à 30 s. En `auto`, un refus, un crash ou une échéance GPU déclenche une seule reprise CPU de l’étape interrompue. En mode Vulkan demandé explicitement, exposer l’échec au lieu de changer de backend.
- Vérifier l’API effective et l’identifiant physique avant de comptabiliser un résultat Vulkan. Le chemin BurnWgpu de `parakeet-rs` demande un backend wgpu automatique. CubeCL sait sélectionner par type et index, mais peut examiner OpenGL ou un adaptateur logiciel si Vulkan est indisponible. Le produit doit imposer Vulkan et exclure les adaptateurs logiciels de cette voie. Vérifier si une API upstream permet de passer un dispositif épinglé, puis mesurer l’adaptation nécessaire avant de stabiliser `--device`.
- Garder le chargement du GPU optionnel. Le même binaire a exécuté l’ASR CPU sans accès au GPU et avec le chargeur Vulkan masqué. Le prototype charge `libc`, `libm` et `libgcc_s` dynamiquement. Refaire le contrôle sur l’artefact produit avant distribution.
- Épingler les poids examinés et auditer les droits de redistribution avant de publier. Garder ORT ou ggml comme solutions de repli d’implémentation si la qualité, la stabilité ou la mise en paquet de Burn ne tient pas sur les configurations prises en charge.
