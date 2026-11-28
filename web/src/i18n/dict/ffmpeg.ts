// ffmpeg on request (ADR 0074): dialog at start and in the settings menu, note before processing.
import type { Dict } from "./index";

export const ffmpeg: Dict = {
  "ffmpeg for videos and HEIC pictures": { de: "ffmpeg für Videos und HEIC-Bilder", fr: "ffmpeg pour les vidéos et les images HEIC", it: "ffmpeg per video e immagini HEIC", es: "ffmpeg para vídeos e imágenes HEIC" },
  "ffmpeg …": { de: "ffmpeg …", fr: "ffmpeg …", it: "ffmpeg …", es: "ffmpeg …" },
  "Choose ffmpeg": { de: "ffmpeg wählen", fr: "Choisir ffmpeg", it: "Scegli ffmpeg", es: "Elegir ffmpeg" },
  "FLOW uses the free program ffmpeg for thumbnails of videos and HEIC pictures (e.g. iPhone photos), video filmstrips and the transcription of voice messages. Without it, everything else works.": {
    de: "FLOW nutzt das freie Programm ffmpeg für Vorschaubilder von Videos und HEIC-Bildern (z. B. iPhone-Fotos), Filmstreifen von Videos und die Transkription von Sprachnachrichten. Ohne ffmpeg funktioniert alles andere.",
    fr: "FLOW utilise le programme libre ffmpeg pour les miniatures des vidéos et des images HEIC (p. ex. photos d’iPhone), les bandes d’images des vidéos et la transcription des messages vocaux. Sans lui, tout le reste fonctionne.",
    it: "FLOW usa il programma libero ffmpeg per le anteprime di video e immagini HEIC (ad es. foto di iPhone), le strisce di fotogrammi dei video e la trascrizione dei messaggi vocali. Senza di esso tutto il resto funziona.",
    es: "FLOW usa el programa libre ffmpeg para las miniaturas de vídeos e imágenes HEIC (p. ej., fotos de iPhone), las tiras de fotogramas de los vídeos y la transcripción de mensajes de voz. Sin él, todo lo demás funciona."
  },
  "ffmpeg is not part of FLOW: it decodes formats such as H.264, HEVC and AAC, which are covered by patents in some countries. Whether you need a patent licence depends on your country and your use; this note is not legal advice.": {
    de: "ffmpeg ist nicht Teil von FLOW: Es dekodiert Formate wie H.264, HEVC und AAC, die in manchen Ländern patentiert sind. Ob du eine Patentlizenz brauchst, hängt von deinem Land und deiner Nutzung ab; dieser Hinweis ist keine Rechtsberatung.",
    fr: "ffmpeg ne fait pas partie de FLOW : il décode des formats comme H.264, HEVC et AAC, couverts par des brevets dans certains pays. La nécessité d’une licence de brevet dépend de votre pays et de votre usage ; cette remarque n’est pas un conseil juridique.",
    it: "ffmpeg non fa parte di FLOW: decodifica formati come H.264, HEVC e AAC, coperti da brevetti in alcuni paesi. Se serve una licenza di brevetto dipende dal tuo paese e dall’uso; questa nota non è una consulenza legale.",
    es: "ffmpeg no forma parte de FLOW: decodifica formatos como H.264, HEVC y AAC, protegidos por patentes en algunos países. Que necesites una licencia de patente depende de tu país y de tu uso; esta nota no es asesoramiento jurídico."
  },
  "In use": { de: "In Verwendung", fr: "Utilisé", it: "In uso", es: "En uso" },
  "set up in FLOW": { de: "in FLOW eingerichtet", fr: "configuré dans FLOW", it: "configurato in FLOW", es: "configurado en FLOW" },
  "next to the program": { de: "neben dem Programm", fr: "à côté du programme", it: "accanto al programma", es: "junto al programa" },
  "installed on the system": { de: "auf dem System installiert", fr: "installé sur le système", it: "installato nel sistema", es: "instalado en el sistema" },
  "Removed.": { de: "Entfernt.", fr: "Supprimé.", it: "Rimosso.", es: "Eliminado." },
  "FFmpeg {version} for Windows by {builder}, linked from ffmpeg.org. Licence {license}. FLOW checks the download against a fixed SHA-256 and keeps only ffmpeg.exe with its licence.": {
    de: "FFmpeg {version} für Windows von {builder}, verlinkt von ffmpeg.org. Lizenz {license}. FLOW prüft den Download gegen einen festen SHA-256 und behält nur ffmpeg.exe mit seiner Lizenz.",
    fr: "FFmpeg {version} pour Windows par {builder}, lié depuis ffmpeg.org. Licence {license}. FLOW vérifie le téléchargement avec un SHA-256 fixe et ne garde que ffmpeg.exe avec sa licence.",
    it: "FFmpeg {version} per Windows di {builder}, collegato da ffmpeg.org. Licenza {license}. FLOW verifica il download con uno SHA-256 fisso e conserva solo ffmpeg.exe con la sua licenza.",
    es: "FFmpeg {version} para Windows de {builder}, enlazado desde ffmpeg.org. Licencia {license}. FLOW comprueba la descarga con un SHA-256 fijo y solo conserva ffmpeg.exe con su licencia."
  },
  "Checking and installing …": { de: "Wird geprüft und installiert …", fr: "Vérification et installation …", it: "Verifica e installazione …", es: "Comprobando e instalando …" },
  "Download ffmpeg ({size})": { de: "ffmpeg herunterladen ({size})", fr: "Télécharger ffmpeg ({size})", it: "Scarica ffmpeg ({size})", es: "Descargar ffmpeg ({size})" },
  "Download again ({size})": { de: "Erneut herunterladen ({size})", fr: "Télécharger à nouveau ({size})", it: "Scarica di nuovo ({size})", es: "Descargar de nuevo ({size})" },
  "Install": { de: "Installieren", fr: "Installer", it: "Installa", es: "Instalar" },
  "Install it with the package manager, then start FLOW again:": { de: "Mit dem Paketmanager installieren, dann FLOW neu starten:", fr: "Installez-le avec le gestionnaire de paquets, puis redémarrez FLOW :", it: "Installalo con il gestore di pacchetti, poi riavvia FLOW:", es: "Instálalo con el gestor de paquetes y vuelve a iniciar FLOW:" },
  "Choose file": { de: "Datei wählen", fr: "Choisir un fichier", it: "Scegli file", es: "Elegir archivo" },
  "Choose file …": { de: "Datei wählen …", fr: "Choisir un fichier …", it: "Scegli file …", es: "Elegir archivo …" },
  "For computers without internet: get ffmpeg (the program or a build ZIP) on another computer and choose it here. FLOW copies it into its configuration folder.": {
    de: "Für Rechner ohne Internet: ffmpeg (das Programm oder eine Build-ZIP) auf einem anderen Rechner holen und hier wählen. FLOW kopiert es in seinen Konfigurationsordner.",
    fr: "Pour les ordinateurs sans internet : récupérez ffmpeg (le programme ou un ZIP de build) sur un autre ordinateur et choisissez-le ici. FLOW le copie dans son dossier de configuration.",
    it: "Per computer senza internet: procura ffmpeg (il programma o uno ZIP di build) su un altro computer e sceglilo qui. FLOW lo copia nella sua cartella di configurazione.",
    es: "Para equipos sin internet: consigue ffmpeg (el programa o un ZIP de compilación) en otro equipo y elígelo aquí. FLOW lo copia en su carpeta de configuración."
  },
  "ffmpeg is set up. It is used for the next processing run.": { de: "ffmpeg ist eingerichtet. Es wird ab der nächsten Verarbeitung verwendet.", fr: "ffmpeg est configuré. Il sera utilisé au prochain traitement.", it: "ffmpeg è configurato. Verrà usato dalla prossima elaborazione.", es: "ffmpeg está configurado. Se usará en el próximo procesamiento." },
  "Don't ask again": { de: "Nicht mehr fragen", fr: "Ne plus demander", it: "Non chiedere più", es: "No volver a preguntar" },
  "FLOW does not ask again at start; ffmpeg can still be set up in the settings menu.": { de: "FLOW fragt beim Start nicht mehr; ffmpeg lässt sich weiter im Einstellungsmenü einrichten.", fr: "FLOW ne redemande plus au démarrage ; ffmpeg reste configurable dans le menu des réglages.", it: "FLOW non lo chiede più all’avvio; ffmpeg si può comunque configurare dal menu delle impostazioni.", es: "FLOW no volverá a preguntar al iniciar; ffmpeg se puede configurar igualmente en el menú de ajustes." },
  "ffmpeg is not set up: videos and HEIC pictures (e.g. iPhone photos) get no thumbnails and no filmstrip.": { de: "ffmpeg ist nicht eingerichtet: Videos und HEIC-Bilder (z. B. iPhone-Fotos) bekommen keine Vorschaubilder und keinen Filmstreifen.", fr: "ffmpeg n’est pas configuré : les vidéos et les images HEIC (p. ex. photos d’iPhone) n’ont ni miniatures ni bande d’images.", it: "ffmpeg non è configurato: video e immagini HEIC (ad es. foto di iPhone) non avranno anteprime né striscia di fotogrammi.", es: "ffmpeg no está configurado: los vídeos y las imágenes HEIC (p. ej., fotos de iPhone) no tendrán miniaturas ni tira de fotogramas." },
  "Set up ffmpeg …": { de: "ffmpeg einrichten …", fr: "Configurer ffmpeg …", it: "Configura ffmpeg …", es: "Configurar ffmpeg …" }
};
