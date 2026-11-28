// Tools in the shared layout (src/launcher/Tool.tsx): steps on the left, "What happens" on the right; plus the actions of the FLOW start page.
import type { Dict } from "./index";

export const tools: Dict = {
  "What happens": { de: "Das passiert", fr: "Ce qui se passe", it: "Cosa succede", es: "Qué sucede" },
  "Job": { de: "Auftrag", fr: "Tâche", it: "Incarico", es: "Tarea" },
  "Hashes": { de: "Hashes", fr: "Hachages", it: "Hash", es: "Hashes" },
  "Read errors": { de: "Lesefehler", fr: "Erreurs de lecture", it: "Errori di lettura", es: "Errores de lectura" },
  "Choose device": { de: "Datenträger wählen", fr: "Choisir le support", it: "Scegli il supporto", es: "Elegir soporte" },
  "Choose case": { de: "Fall wählen", fr: "Choisir le cas", it: "Scegli il caso", es: "Elegir caso" },
  "Set up search": { de: "Suche einrichten", fr: "Configurer la recherche", it: "Configura la ricerca", es: "Configurar la búsqueda" },
  "1 device without access.": { de: "1 Datenträger ohne Zugriff.", fr: "1 support sans accès.", it: "1 supporto senza accesso.", es: "1 soporte sin acceso." },
  "{n} devices without access.": { de: "{n} Datenträger ohne Zugriff.", fr: "{n} supports sans accès.", it: "{n} supporti senza accesso.", es: "{n} soportes sin acceso." },
  "Internal disks and USB devices need administrator rights.": { de: "Interne Platten und USB-Datenträger brauchen Administratorrechte.", fr: "Les disques internes et les supports USB nécessitent des droits d'administrateur.", it: "I dischi interni e i supporti USB richiedono i diritti di amministratore.", es: "Los discos internos y los soportes USB requieren derechos de administrador." },
  "optional, recorded in the image report": { de: "optional, stehen im Bericht zum Image", fr: "facultatif, figurent dans le rapport de l'image", it: "facoltativi, riportati nel rapporto dell'immagine", es: "opcional, constan en el informe de la imagen" },
  "Write protection active.": { de: "Schreibschutz aktiv.", fr: "Protection en écriture active.", it: "Protezione da scrittura attiva.", es: "Protección contra escritura activa." },
  "The source is reported as write-protected.": { de: "Die Quelle ist als schreibgeschützt gemeldet.", fr: "La source est signalée comme protégée en écriture.", it: "La sorgente è segnalata come protetta da scrittura.", es: "El origen se indica como protegido contra escritura." },
  "copy into the case folder (up to {size} per file)": { de: "in den Fallordner kopieren (bis {size} je Datei)", fr: "copier dans le dossier du cas (jusqu'à {size} par fichier)", it: "copia nella cartella del caso (fino a {size} per file)", es: "copiar a la carpeta del caso (hasta {size} por archivo)" },
  "copy all into the case folder": { de: "alle in den Fallordner kopieren", fr: "tout copier dans le dossier du cas", it: "copia tutto nella cartella del caso", es: "copiar todo a la carpeta del caso" },
  "thumbnails only": { de: "nur Vorschaubilder", fr: "miniatures uniquement", it: "solo anteprime", es: "solo miniaturas" },
  "Runs locally, without network. The image is only read.": { de: "Läuft lokal, ohne Netzwerk. Das Image wird nur gelesen.", fr: "S'exécute localement, sans réseau. L'image est seulement lue.", it: "Viene eseguito in locale, senza rete. L'immagine viene solo letta.", es: "Se ejecuta en local, sin red. La imagen solo se lee." },
  "An agent looks for data in the image that the catalog does not read yet and writes a description file for it.": { de: "Ein Agent sucht Daten im Image, die der Katalog noch nicht liest, und schreibt dafür ein Beschreibungsfile.", fr: "Un agent recherche dans l'image des données que le catalogue ne lit pas encore et rédige un fichier de description.", it: "Un agente cerca nell'immagine dati che il catalogo non legge ancora e scrive un file di descrizione.", es: "Un agente busca en la imagen datos que el catálogo aún no lee y escribe un archivo de descripción." },
  "Data in the image that the catalog does not read yet": { de: "Daten im Image, die der Katalog noch nicht liest", fr: "Données de l'image que le catalogue ne lit pas encore", it: "Dati nell'immagine che il catalogo non legge ancora", es: "Datos de la imagen que el catálogo aún no lee" },
  "Describe": { de: "Beschreiben", fr: "Décrire", it: "Descrivere", es: "Describir" },
  "Review": { de: "Prüfen", fr: "Vérifier", it: "Verificare", es: "Comprobar" },
  "against the ground truth, if present": { de: "gegen die Ground Truth, falls vorhanden", fr: "par rapport à la ground truth, si elle existe", it: "rispetto alla ground truth, se presente", es: "frente a la ground truth, si existe" },
  "Prepare pull request": { de: "Pull Request vorbereiten", fr: "Préparer la pull request", it: "Preparare la pull request", es: "Preparar la pull request" },
  "You see everything before anything leaves": { de: "Sie sehen alles, bevor etwas hinausgeht", fr: "Vous voyez tout avant que quoi que ce soit ne sorte", it: "Vedete tutto prima che qualcosa esca", es: "Usted ve todo antes de que salga algo" },
  "Nothing is published without explicit confirmation.": { de: "Veröffentlicht wird nur nach ausdrücklicher Bestätigung.", fr: "Rien n'est publié sans confirmation explicite.", it: "Nulla viene pubblicato senza conferma esplicita.", es: "No se publica nada sin confirmación expresa." }
};
