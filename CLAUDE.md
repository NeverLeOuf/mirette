# Mirette

Le téléphone devient la caméra du PC. But : l'app que les autres ne sont pas : gratuite, fluide, légère, belle. Répondre en français.

## Choix faits
- PC : Rust, Linux d'abord (testé sur KDE Wayland, carte AMD). Téléphone : une simple page web (`web/index.html`), rien à installer.
- WebRTC par str0m, H.264, page servie en HTTPS avec un certificat auto-signé. Le QR code porte le jeton dans le fragment de l'adresse.
- Nom fixe `mirette.local` (`src/mdns.rs`) : répondeur mDNS maison, qui cohabite avec Avahi. Nom choisi une fois (`Config::host`), `mirette-2` si un autre PC l'a déjà. Il répond aussi « pas d'IPv6 » (NSEC).
- Certificats (`cert` dans `src/web.rs`) : un par nom ou adresse, dans `certificats/`, jamais refait avant 790 jours. Un certificat commun changerait à chaque réseau et le téléphone avertirait de nouveau. Le nom est choisi par SNI, l'adresse par la connexion.
- Le QR code mène en HTTP à l'adresse IP (toujours joignable). `web/bienvenue.html` explique l'avertissement, puis envoie vers le nom en HTTPS ; si le certificat est déjà accepté, elle passe sans rien montrer. Même port pour HTTP et HTTPS.
- Pas de `start_url` dans le manifeste : l'icône de l'écran d'accueil garde l'adresse avec la clé.
- Étapes de connexion (`State::reach`, `blocked`) : des offres répétées sans liaison veulent dire que l'UDP ne passe pas.
- Pare-feu (`net::firewall`) : firewalld dit si le port est ouvert, ufw cache ses règles. `firewall-cmd` refuse `--add-port` et `--add-service` ensemble.
- Décodage GStreamer sur la carte graphique (`vah264dec` → `vapostproc` → NV12), repli processeur. NV12 → YUY2 dans `src/yuy2.rs` : le pilote AMD refuse YUY2 en sortie de `vapostproc`.
- Caméra virtuelle PipeWire (`src/cam_pw.rs`). Sortie v4l2loopback facultative (`src/cam_v4l.rs`) pour les apps Chromium, où la caméra PipeWire est coupée par défaut.
- La caméra du téléphone se ferme quand personne ne regarde. `Hub::live_wanted()` décide ; elle reste ouverte 6 s après la connexion pour que le débit se stabilise.
- Réponse WebRTC (`tune` dans `src/rtc.rs`) : H.264 annoncé au niveau 5.2 et profil High en tête. Les réglages par défaut de str0m (niveau 3.1, pas de profil 640c) brident l'iPhone. Sans décodeur capable (`video::high_ready`), le profil simple passe devant : OpenH264 garde une image en réserve en High.
- Rotation : le téléphone envoie l'image telle que le capteur la voit, avec un angle (extension `video-orientation`). Le PC la redresse (`yuy2::turn`), par le processeur : le cadre est d'abord découpé par la carte graphique. Refuser l'extension pour que le téléphone tourne l'image lui-même n'est pas sûr : dans notre essai, Chromium n'envoyait alors plus rien. Attention, str0m nomme l'angle de l'image reçue, pas celui qui la redresse.
- Débit visé : `Config::kbps`, 11 Mbit/s en 1080p30. Mesuré à 14 : 7 ms de retard en plus et une cadence irrégulière. La 4K ne sert qu'à filmer ; la sortie reste en 1080p.
- Cadence (`src/pace.rs`) : chaque image est retenue quelques millisecondes (8 en moyenne au plus), selon l'irrégularité mesurée du réseau.
- Écran du téléphone : Safari n'accorde `wakeLock` que juste après un toucher. La page le redemande à chaque geste et affiche un bouton jaune tant qu'elle ne l'a pas ; le PC l'affiche aussi (`Info::doze`). La vidéo cachée à la NoSleep.js ne marche pas avec WebRTC.
- Le téléphone envoie un « ping » toutes les 3 s et au retour de veille ; sans réponse en 1,5 s, il se reconnecte.
- Aperçu (`src/screen.rs`) : l'image YUY2 est convertie par un shader, en pleine définition.
- « Suivre » (`src/follow.rs`) : visages cherchés 4 fois par seconde par rustface (modèle `assets/visages.bin`), sur l'image déjà recadrée puis ramenée aux coordonnées du téléphone. Tout geste sur le cadre reprend la main (`State::by_hand`).
- Rendu (`yuy2::adjust`) : une table par composante, sur l'image finale, donc identique avec ou sans carte graphique.
- Micro (`src/mic_pw.rs`) : coupé par défaut. Le téléphone ne l'ouvre que si une application écoute, et jamais en pause.
- Arrière-plan (`src/fond.rs`) : silhouette de 256×144 par le modèle MediaPipe (`assets/silhouette.onnx`, Apache 2.0) et `tract`, en Rust pur. Tant que la silhouette manque, toute l'image est floutée : ne jamais laisser voir la pièce. La « Lampe douce » se sert de la même silhouette.
- La mise en forme de l'image tourne derrière une file `leaky` d'une image (`src/video.rs`) : sans elle, un effet trop lent accumulait jusqu'à 465 ms de retard.
- « Sans bruit » (`Voice` dans `src/mic_pw.rs`) : RNNoise par `nnnoiseless`, coupé par défaut.
- `tract` est compilé en `opt-level = "s"` sauf `tract-linalg` : 6 Mo de moins, même vitesse.
- Une scène garde objectif, cadre, miroir, suivi, arrière-plan et rendu. Trois scènes, touches 1 à 3.
- Le PC envoie l'état voulu complet par le canal de données ; le téléphone l'applique.
- Style viseur : fond #0e1416, jaune #f5c531 = actif ou aperçu, rouge #ff4a3d = réellement vu par une application. Jamais de rouge pour un simple aperçu.

## Commandes
- `cargo test --release` : 27 tests. `carte_graphique` demande un GPU VA-API ; sans lui, il se termine sans rien vérifier.
- `cargo build --release`. L'option `--features essai` ajoute les captures d'écran (`MIRETTE_CAPTURE`).
- Paquets système : GStreamer 1.x et ses greffons base, good, bad, ugly ou libav ; PipeWire ; clang.

## Versions publiées
- Tout changement de l'application sur `main` publie une version GitHub avec `Mirette-x86_64.AppImage` (`.github/workflows/version.yml`). Numéro : les deux premiers nombres de `Cargo.toml`, puis le numéro d'exécution.
- `paquet/appimage.sh` fabrique, `paquet/essai.sh [image Docker]` lance le résultat dans un système vierge. Fabriquer sur Ubuntu 24.04 : sa glibc fixe les systèmes acceptés.
- libva, libpipewire et les pilotes graphiques viennent toujours du PC : un libva embarqué refuserait les pilotes plus récents que lui. Un nouvel élément GStreamer doit être ajouté aux deux scripts.
- L'AppImage se range elle-même dans le menu au lancement (`install` dans `src/main.rs`), ce qui remplace le `install.sh` prévu plus bas.
- Charles met à jour avec Shelly (CachyOS), qui lit `releases/latest` sans compte : les versions doivent être publiques. Ne pas renommer `Mirette-x86_64.AppImage` ni son `.zsync`, dont l'adresse est inscrite dans chaque AppImage déjà installée.
- Shelly renomme le fichier à chaque mise à jour. D'où `demarrage.sh`, qui retrouve le plus récent, et l'entrée de menu que Mirette n'écrit pas si un gestionnaire en a déjà une.
- Pas de Windows : il faudrait remplacer PipeWire, le décodage VA-API, l'icône et les commandes système.

## Mesuré, téléphone simulé sur le même PC
1080p : 17 ms en médiane, environ 5 % d'un cœur, 88 Mo. Ne compte ni le capteur du téléphone ni le Wi-Fi.
Dans le cloud, liaison coupée sans prévenir : image revenue en 2 s. Wi-Fi imité (0 à 20 ms d'à-coups) : 95 % des images à moins de 36 ms d'écart, contre 46 sans la cadence ; le PC ajoute environ 14 ms, contre 9.
Dans le cloud, sans carte graphique : 2,1 ms par recherche de visages, 1,1 ms par image pour le rendu en 1080p.
Arrière-plan en 1080p sur 4 cœurs du cloud : 14,5 ms par image pour le flou, 11 pour une image, 10 pour la lampe seule ; rien quand tout est éteint. De bout en bout sur cette machine chargée : 39 ms de retard contre 17.
Connexion, Chromium sur un réseau imité : 0,2 s après le toucher, 0,3 s après un nouveau scan. Mirette relancée : revenu en 0,2 à 0,5 s. Adresse du PC changée : le nom suit en moins de 2 s, mais Chromium garde l'ancienne près d'une minute (57 s mesurées).
Essai de bout en bout dans le cloud : Chromium doit ouvrir `https://127.0.0.1:7443`, et WirePlumber 0.4 se lance en deux (`-c main.conf`, `-c policy.conf`).

## Reste à faire
1. Mesurer si les 6 s d'ouverture suppriment le retard du premier démarrage (jusqu'à 860 ms avant). Code écrit, effet non mesuré.
2. Sur l'iPhone de Charles : niveau 5.2, verrou d'écran, 4K. Tout cela n'a été essayé qu'avec Chromium et un Safari imité.
3. `install.sh` (entrée de menu, icône, `--remove`) et `README.md` avec les limites réelles.
4. Sur le PC de l'utilisateur seulement : vrai iPhone et Android, Firefox, Discord, v4l2loopback, micro, « Figées » (netteté et lumière), alerte de batterie, suivi avec le recadrage de la carte graphique, choix d'une image d'arrière-plan, bouton du pare-feu, icône de la barre système, 60 i/s, USB.

Risque ouvert : iOS pourrait refuser la caméra avec un certificat seulement accepté à la main.
