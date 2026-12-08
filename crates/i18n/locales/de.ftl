# Deutsch: the interface translated from en.ftl (crates/i18n).

language-name = Deutsch
open = Öffnen …
open-recent = Zuletzt geöffnet
close-tab = Tab schließen
cancel = Abbrechen
close = Schließen
copy-as-markdown = Als Markdown kopieren
copy = Kopieren
select-all = Alles auswählen
fit-width = An Breite anpassen
fit-page = An Seite anpassen
zoom-percent = { $percent } %
reveal-finder = Im Finder zeigen
reveal-explorer = Im Explorer zeigen
reveal-folder = Im Ordner zeigen
done = Fertig
open-a-pdf = PDF öffnen
tab-opening = Wird geöffnet
tab-failed = Öffnen fehlgeschlagen
tab-edited = Bearbeitet
tab-attention = Aufmerksamkeit nötig
tabs = Tabs
main-menu = Hauptmenü
close-other-tabs = Andere Tabs schließen
close-tabs-right = Tabs rechts schließen
sidebar = Seitenleiste
goto-of = von { $count }
go-to-page-help = Gehe zu Seite
zoom-out-help = Verkleinern
zoom = Zoom
zoom-in-help = Vergrößern
find = Suchen
find-invalid = Ungültiges Muster
find-no-matches = Keine Treffer
find-hit-page = Seite { $page }
previous-match = Vorheriger Treffer
next-match = Nächster Treffer
replace-with = Ersetzen durch
replace-match = Ersetzen
replace-all = Alle ersetzen
replace-done = Ersetzt: { $count }
replace-refused = Nicht ersetzt: { $count }
replace-failed = Ersetzen fehlgeschlagen
replace-toggle = Ersetzen
replace-menu = Ersetzen …
replace-skipped-layout = { $count ->
    [one] { $count } Treffer ließ sich nicht ersetzen, ohne das Layout seiner Zeile zu ändern
   *[other] { $count } Treffer ließen sich nicht ersetzen, ohne das Layout ihrer Zeilen zu ändern
}
replace-skipped-lines = { $count ->
    [one] { $count } Treffer reicht über zwei Zeilen
   *[other] { $count } Treffer reichen über zwei Zeilen
}
replace-skipped-styles = { $count ->
    [one] { $count } Treffer mischt Textstile
   *[other] { $count } Treffer mischen Textstile
}
replace-skipped-text = { $count ->
    [one] { $count } Treffer steht in Text, der sich noch nicht bearbeiten lässt
   *[other] { $count } Treffer stehen in Text, der sich noch nicht bearbeiten lässt
}
replace-skipped-other = { $count ->
    [one] { $count } Treffer ließ sich nicht sauber ersetzen
   *[other] { $count } Treffer ließen sich nicht sauber ersetzen
}
replace-pages = { $count ->
    [one] Seite { $pages }
   *[other] Seiten { $pages }
}
outline = Gliederung
add-bookmark = Lesezeichen hinzufügen
generate-outline = Gliederung erstellen
filter = Filtern
filter-outline-label = Gliederung filtern
outline-no-matches = Keine passenden Einträge.
outline-looking = Suche nach Überschriften …
outline-empty = Keine Lesezeichen. Für die angezeigte Seite eines hinzufügen ({ $keys }) oder eine Gliederung aus den Überschriften erstellen.
collapse = Einklappen
expand = Ausklappen
outline-row-matches = Treffer
empty-hint = { $keys } oder Dateien hier ablegen
recent = Zuletzt verwendet
cant-open = { $name } kann nicht geöffnet werden
open-missing = Die Datei ist nicht mehr da. Sie wurde vielleicht verschoben, umbenannt oder gelöscht.
open-denied = Du hast keine Berechtigung, diese Datei zu lesen.
open-folder = Das ist ein Ordner, kein PDF.
open-empty = Die Datei ist leer.
open-not-pdf = Diese Datei ist kein PDF.
open-damaged = Die Datei ist beschädigt und lässt sich nicht reparieren.
open-truncated = Die Datei ist unvollständig: Im vorhandenen Teil ist keine ihrer Seiten enthalten.
open-unreadable = Die Datei konnte nicht gelesen werden.
open-details = Details
open-hide-details = Details ausblenden
open-in-split-view = In Split View öffnen
choose-a-document = Dokument auswählen
this-document = Dieses Dokument
swap-sides = Bereiche tauschen
stack-top-and-bottom = Übereinander anordnen
side-by-side = Nebeneinander anordnen
separate-views = Getrennte Ansichten
close-left-pane = Linken Bereich schließen
close-right-pane = Rechten Bereich schließen
close-top-pane = Oberen Bereich schließen
close-bottom-pane = Unteren Bereich schließen
split-right-ahead = { $count ->
    [one] Rechts ist { $count } Seite voraus
   *[other] Rechts ist { $count } Seiten voraus
}
split-left-ahead = { $count ->
    [one] Links ist { $count } Seite voraus
   *[other] Links ist { $count } Seiten voraus
}
split-bottom-ahead = { $count ->
    [one] Unten ist { $count } Seite voraus
   *[other] Unten ist { $count } Seiten voraus
}
split-top-ahead = { $count ->
    [one] Oben ist { $count } Seite voraus
   *[other] Oben ist { $count } Seiten voraus
}
split-pane-of = { $n } von 2
split-other-pane = Anderen Bereich anzeigen
compare-with = Vergleichen mit …
compare = Vergleichen
compare-with-current-tab = Mit aktuellem Tab vergleichen
stop-comparing = Vergleich beenden
next-change = Nächste Änderung
previous-change = Vorherige Änderung
change-n-of = { $n } von { $count }
changes-count = { $count ->
    [one] { $count } Änderung
   *[other] { $count } Änderungen
}
no-differences = Keine Unterschiede
comparing = Wird verglichen …
comparing-percent = Wird verglichen … { $percent } %
little-in-common = Diese Dokumente haben wenig gemeinsam
changes = Änderungen
changes-kinds = Hinzugefügt: { $added } · Gelöscht: { $deleted } · Geändert: { $changed } · Verschoben: { $moved }
old-side = Alt
new-side = Neu
synced-by-content = Nach Inhalt synchronisiert
only-in-new = Nur in Neu
not-in-new = Nicht in Neu
page-moved = Verschoben
page-changed = Seite geändert
page-only-in-new = Seite nur in Neu
page-not-in-new = Seite nicht in Neu
drawing-changed = Zeichnung geändert
field-changed = { $name }: „{ $old }“ → „{ $new }“
comment-changed = { $name } geändert
words-replaced = „{ $old }“ → „{ $new }“
words-moved = „{ $text }“ verschoben
words-added = { $count ->
    [one] { $count } Wort hinzugefügt
   *[other] { $count } Wörter hinzugefügt
}
words-added-text = „{ $text }“ hinzugefügt
words-deleted = { $count ->
    [one] { $count } Wort gelöscht
   *[other] { $count } Wörter gelöscht
}
words-deleted-text = „{ $text }“ gelöscht
change-map-page = Seite { $page } · { $count ->
    [one] { $count } Änderung
   *[other] { $count } Änderungen
}
settings = Einstellungen
troubleshooting = Fehlerbehebung
debug-logs = Debug-Protokolle
debug-logs-about = Mehr Details im Protokoll, um Probleme zu finden
log-file = Protokolldatei
log-not-written = Nicht geschrieben: Es gibt keinen Protokollordner
menu-file = Datei
menu-edit = Bearbeiten
menu-view = Darstellung
menu-bookmarks = Lesezeichen
menu-window = Fenster
save = Sichern
save-as = Sichern unter …
save-repaired-copy = Reparierte Kopie sichern …
reduce-file-size = Dateigröße reduzieren …
encrypt = Verschlüsseln …
properties = Eigenschaften …
save-as-pdf = Als PDF sichern …
print = Drucken …
export = Exportieren
export-text = Text …
export-markdown = Markdown …
export-word = Word …
export-excel = Excel …
export-as-text = Als Text exportieren
export-as-markdown = Als Markdown exportieren
export-as-word = Als Word exportieren
export-as-excel = Als Excel exportieren
export-pages = Seiten
export-pages-all = Alle
export-pages-current = Aktuelle Seite
export-pages-range = Bereich
export-range = Seiten zum Exportieren
export-range-example = 1-5, 8
export-range-invalid = { $count ->
    [one] Seiten wie 1-5, 8 eingeben (das Dokument hat eine Seite).
   *[other] Seiten wie 1-5, 8 eingeben (das Dokument hat { $count } Seiten).
}
export-images = Bilder in einem Ordner daneben sichern
export-page-marks = Seitenanfänge kennzeichnen
export-front-matter = Die Angaben zum Dokument oben hinzufügen
export-layout = Layout
export-layout-paragraphs = Absätze
export-layout-lines = Zeilen wie auf der Seite
export-layout-keep = Layout beibehalten
export-form-feeds = Seiten durch Seitenvorschubzeichen trennen
export-sheets = Tabellenblätter
export-sheets-table = Pro Tabelle
export-sheets-page = Pro Seite
export-sheets-document = Ein Blatt
export-ocr = Text in gescannten Seiten erkennen
export-button = Exportieren …
export-working = Wird exportiert …
export-failed = Export fehlgeschlagen: { $error }
settings-menu = Einstellungen …
undo = Widerrufen
redo = Wiederholen
rotate-left = Nach links drehen
rotate-right = Nach rechts drehen
duplicate-pages = Seiten duplizieren
delete-pages = Seiten löschen
insert-blank-page = Leere Seite einfügen
insert-from-file = Aus Datei einfügen …
extract-pages = Seiten extrahieren …
crop = Zuschneiden …
page-size = Seitengröße …
sign = Signieren …
stamp = Wasserzeichen …
number-pages = Seiten nummerieren …
add-image = Bild hinzufügen …
find-menu = Suchen …
find-next = Weitersuchen
find-previous = Vorheriges suchen
zoom-in = Vergrößern
zoom-out = Verkleinern
single-page = Einzelne Seite
two-pages = Zwei Seiten
page-grid = Seitenraster
cover-page-alone = Deckblatt allein
right-to-left = Rechts nach links
go-to-page = Gehe zu Seite …
back = Zurück
forward = Vorwärts
toggle-sidebar = Seitenleiste ein-/ausblenden
pages = Seiten
customize-toolbar = Werkzeugleiste anpassen …
split-view = Split View
toggle-split-view = Split View ein-/ausblenden
close-pane = Bereich schließen
sync-scrolling = Scrollen synchronisieren
match-pages = Seiten angleichen
rename-bookmark = Lesezeichen umbenennen
delete-bookmark = Lesezeichen löschen
set-bookmark-to-current-view = Lesezeichen auf aktuelle Ansicht setzen
indent-bookmark = Lesezeichen einrücken
outdent-bookmark = Lesezeichen ausrücken
expand-all = Alles ausklappen
collapse-all = Alles einklappen
filter-outline = Gliederung filtern
generate-outline-from-contents = Gliederung aus Inhaltsverzeichnis erstellen
generate-outline-from-headings = Gliederung aus Überschriften erstellen
use-generated-outline = Generierte Gliederung verwenden
discard-generated-outline = Generierte Gliederung verwerfen
show-next-tab = Nächsten Tab anzeigen
show-previous-tab = Vorherigen Tab anzeigen
exit = Beenden
quit = Beenden
tools-add = { $name } hinzufügen
reset-to-default = Auf Standard zurücksetzen
page-layout = Seitenlayout
pages-per-row = Seiten pro Zeile
colour = Farbe
colour-yellow = Gelb
colour-green = Grün
colour-blue = Blau
colour-purple = Violett
colour-red = Rot
colour-black = Schwarz
colour-white = Weiß
markup-highlight = Hervorheben
markup-underline = Unterstreichen
markup-strike-through = Durchstreichen
markup-note = Notiz
markup-rectangle = Rechteck
markup-fill = Füllung
markup-fill-none = Keine
markup-arrow = Pfeil
markup-redact = Schwärzen
markup-edit-text = Text bearbeiten
markup-text-size = Größe
markup-text-box = Textfeld
markup-move-left = Nach links verschieben
markup-move-right = Nach rechts verschieben
markup-move-up = Nach oben verschieben
markup-move-down = Nach unten verschieben
markup-delete-note = Notiz löschen
page-n = Seite { $n }
page-failed = Seite konnte nicht dargestellt werden
pages-duplicate = Duplizieren
pages-delete = Löschen
pages-extract = Extrahieren …
pages-field = Seiten
scope-this-page = Diese Seite
scope-all = Alle
scope-odd = Ungerade
scope-even = Gerade
scope-range = Bereich
crop-apply-to = Anwenden auf
crop-misses-pages = Der Rahmen liegt außerhalb dieser Seiten
crop-needs-box = Zuerst einen Rahmen auf der Seite aufziehen
crop-note = Blendet aus, was außerhalb des Rahmens liegt. Schwärzen entfernt Inhalte.
crop-fit-to-content = An Inhalt anpassen
crop-reset = Zurücksetzen
crop-button = Zuschneiden
crop-button-help = Eingabe. Blendet aus, was außerhalb des Rahmens liegt; Schwärzen entfernt Inhalte
page-size-title = Seitengröße
page-size-about = Legt Seiten auf anderes Papier. Beim Skalieren bleibt alles erhalten; in Originalgröße wird ausgeblendet, was über den neuen Rand hinausragt.
page-size-size = Größe
paper-letter = US Letter
paper-legal = US Legal
paper-custom = Benutzerdefiniert
page-size-width = Breite
page-size-height = Höhe
page-size-unit = Einheit
page-size-content = Inhalt
page-size-scale-to-fit = Skalieren
page-size-keep-centred = Größe halten, zentriert
page-size-note = { $count ->
    [one] Auf { $count } Seite. Jede Seite behält ihre Ausrichtung.
   *[other] Auf { $count } Seiten. Jede Seite behält ihre Ausrichtung.
}
page-size-invalid = Breite und Höhe müssen zwischen ¼ Zoll und 200 Zoll liegen
page-size-change = Größe ändern
save-changes = Änderungen an „{ $name }“ sichern?
save-changes-about = Ohne Sichern gehen die Änderungen verloren.
dont-save = Nicht sichern
save-as-title = Sichern unter
save-repaired-copy-title = Reparierte Kopie sichern
repaired-copy-name = { $name } (repariert).pdf
repaired-notice = Diese Datei war beschädigt. { $app } hat sie für die Anzeige repariert; die Datei auf dem Datenträger ist unverändert.
insert-dialog-title = Seiten einfügen aus:
extract-dialog-title = Seiten extrahieren nach:
extract-file-name = { $name } (Seiten).pdf
add-image-title = Bild hinzufügen
images-filter = Bilder
untitled = Unbenannt
untitled-n = Unbenannt { $n }
cant-edit = „{ $name }“ kann nicht bearbeitet werden: { $error }
cant-show-edit = Die Bearbeitung kann nicht angezeigt werden: { $error }
needs-a-page = Ein Dokument braucht mindestens eine Seite
cant-insert = „{ $name }“ kann nicht eingefügt werden: { $error }
cant-save = „{ $name }“ kann nicht gesichert werden: { $error }
not-saved-appended = Nicht gesichert: { $name } wäre nur ergänzt statt neu geschrieben worden
not-saved-doesnt-open = Nicht gesichert: Das Ergebnis lässt sich nicht öffnen ({ $error })
not-saved-page-count = { $got ->
    [one] Nicht gesichert: Das Ergebnis hat eine Seite statt { $want }
   *[other] Nicht gesichert: Das Ergebnis hat { $got } Seiten statt { $want }
}
not-saved-redactions = { $count ->
    [one] Nicht gesichert: { $count } Zeichen verbleibt unter den Schwärzungen („{ $sample }“)
   *[other] Nicht gesichert: { $count } Zeichen verbleiben unter den Schwärzungen („{ $sample }“)
}
not-saved-unchecked = Nicht gesichert: Das Ergebnis konnte nicht geprüft werden ({ $error })
cant-read = „{ $name }“ kann nicht gelesen werden: { $error }
cant-add = „{ $name }“ kann nicht hinzugefügt werden: { $error }
cant-add-images = Die Bilder können nicht hinzugefügt werden: { $error }
cant-make-from-images = Aus den Bildern kann kein Dokument erstellt werden: { $error }
outline-still-reading = Die Gliederung wird noch gelesen; bitte gleich noch einmal versuchen.
outline-no-contents = Keine Inhaltsseiten mit Links für eine Gliederung gefunden.
outline-no-headings = Keine Überschriften für eine Gliederung gefunden.
outline-cant-make = Gliederung kann nicht erstellt werden: { $error }
apply = Anwenden
size-mb = { $size } MB
size-kb = { $size } KB
size-bytes = { $count ->
    [one] { $count } Byte
   *[other] { $count } Byte
}
month-1 = Jan.
month-2 = Feb.
month-3 = März
month-4 = Apr.
month-5 = Mai
month-6 = Juni
month-7 = Juli
month-8 = Aug.
month-9 = Sept.
month-10 = Okt.
month-11 = Nov.
month-12 = Dez.
date = { $day }. { $month } { $year }
date-time = { $date }, { $time }
reduce-title = Dateigröße reduzieren
reduce-about = Eine kleinere Kopie von „{ $name }“, geprüft, dass sie sich öffnen lässt und alle Seiten enthält.
reduce-lossless = Verlustfrei
reduce-balanced = Ausgewogen
reduce-smallest = Kleinste
reduce-compression = Komprimierung
reduce-lossless-about = Streams werden gepackt und neu komprimiert; die Seiten sehen genau gleich aus.
reduce-balanced-about = Außerdem: Bilder mit mehr als 150 dpi werden verkleinert und als JPEG gespeichert, gut zum Lesen und Drucken.
reduce-smallest-about = Außerdem: Bilder mit mehr als 72 dpi werden verkleinert und als JPEG mit geringerer Qualität gespeichert, für den Bildschirm.
reduce-working = Die Größe wird ermittelt …
reduce-cant = Komprimierung nicht möglich: { $error }
reduce-no-smaller = Aktuell { $size }; Komprimieren würde es nicht kleiner machen.
reduce-smaller = Von { $before } auf { $after }, { $percent } % kleiner
reduce-target = Zielgröße
reduce-target-about = Die feinste Kopie, die unter die gewählte Größe passt: Bilder werden nur so weit wie nötig verkleinert und als JPEG gesichert, nie unter 72 dpi.
reduce-target-sizes = Höchstgröße
reduce-target-other = Andere
reduce-target-invalid = Eine Größe wie 2 MB oder 500 KB eingeben
reduce-target-met = Von { $before } auf { $after }, { $percent } % kleiner, unter { $target }
reduce-target-already = Aktuell { $size }; schon unter { $target }.
reduce-target-missed = Die kleinste lesbare Kopie hat { $after }, noch über { $target }
reduce-signed = Das Reduzieren entfernt die digitale Signatur; „Kopie sichern“ behält die signierte Datei.
reduce-unsaved-kept = Ungesicherte Änderungen werden mit der Kopie gesichert.
reduce-save-copy = Kopie sichern …
reduce-save-title = Reduzierte Kopie sichern
reduce-file-name = { $name } (reduziert).pdf
result-page-count = { $got ->
    [one] das Ergebnis hat eine Seite statt { $want }
   *[other] das Ergebnis hat { $got } Seiten statt { $want }
}
result-doesnt-open = das Ergebnis lässt sich nicht öffnen ({ $error })
cant-write = Datei { $name } kann nicht geschrieben werden: { $error }
not-saved = Nicht gesichert: { $error }
encrypt-title = „{ $name }“ verschlüsseln
encrypt-about = Wer es öffnet, benötigt das Passwort (AES-256). Ein vergessenes Passwort kann nicht wiederhergestellt werden.
encrypt-button = Verschlüsseln
password = Passwort
password-verify = Bestätigen
password-dialog-about = „{ $name }“ benötigt zum Öffnen ein Passwort. Ein neues Passwort eingeben, um es zu ändern, oder das Passwort entfernen, damit jeder es öffnen kann.
password-change = Passwort ändern
password-remove = Passwort entfernen
password-needed = Ein Passwort eingeben.
passwords-differ = Die Passwörter stimmen nicht überein.
password-locked = { $name } ist gesperrt
password-agent-waiting = { $agent } wartet darauf, die Datei zu öffnen. Das Passwort bleibt in { $app }.
password-didnt-work = Dieses Passwort hat nicht funktioniert
password-show = Passwort anzeigen
password-hide = Passwort ausblenden
password-unlock = Entsperren
password-protected-about = Zum Öffnen das Passwort eingeben.
properties-title = Eigenschaften
meta-title = Titel
meta-author = Autor
meta-subject = Thema
meta-keywords = Stichwörter
meta-application = Anwendung
meta-producer = Erzeuger
meta-created = Erstellt
meta-modified = Geändert
meta-pdf-version = PDF-Version
meta-size = Größe
meta-password-yes = Ja (AES)
meta-password-none = Keins
number-pages-title = Seiten nummerieren
number-pages-about = Seitenzahlen oder Bates-Nummern für juristische Unterlagen werden auf den Seiten eingefügt.
stamp-title = Wasserzeichen
stamp-about = Ein Wasserzeichen über die Seiten oder ein Stempel am Rand wird hinzugefügt.
stamp-add = Wasserzeichen hinzufügen
stamp-style = Stil
stamp-format = Format
stamp-position = Position
stamp-size = Größe
stamp-opacity = Deckkraft
stamp-text = Text
stamp-prefix = Präfix
stamp-start-at = Beginnen bei
stamp-digits = Stellen
stamp-page-numbers = Seitenzahlen
stamp-bates = Bates
stamp-watermark = Wasserzeichen
stamp-stamp = Stempel
stamp-format-page = Seite { $n }
stamp-format-of = { $n } von { $pages }
stamp-text-help = { $page }, { $pages } und { $file } werden eingesetzt.
at-top-left = Oben links
at-top = Oben
at-top-right = Oben rechts
at-left = Links
at-centre = Mitte
at-right = Rechts
at-bottom-left = Unten links
at-bottom = Unten
at-bottom-right = Unten rechts
stamp-all-pages = Alle Seiten
stamp-selected-pages = { $count ->
    [one] Ausgewählte Seite
   *[other] { $count } ausgewählte Seiten
}
stamp-preview = Vorschau
stamp-on-pages = { $count ->
    [one] Auf { $count } Seite.
   *[other] Auf { $count } Seiten.
}
stamp-start-invalid = „Beginnen bei“ akzeptiert nur ganze Zahlen.
stamp-digits-invalid = Zulässig sind 1 bis 12 Stellen.
stamp-text-needed = Stempeltext eingeben.
clear = Leeren
sign-help = Signieren
sign-signatures = Signaturen
sign-click-where = Klicken, um die Signatur zu platzieren
sign-signature-n = Signatur { $n }
sign-place = Auf einer Seite platzieren
sign-delete = Signatur löschen
sign-create = Signatur erstellen …
sign-new-title = Neue Signatur
sign-new-about = Zeichnen, eingeben oder ein Bild davon verwenden. Sie wird so auf der Seite platziert, wie sie hier erscheint.
sign-from = Signatur aus
sign-draw = Zeichnen
sign-type = Eingeben
sign-image = Bild
sign-here = Hier unterschreiben
sign-pad = Signaturfeld
sign-typed-empty = Name als Signatur
sign-image-empty = Ein Foto oder Scan der Signatur auf hellem Papier
sign-ink = Tinte
sign-name = Name
sign-your-name = Name
sign-image-note = Das Papier wird entfernt; nur die Tinte wird platziert.
sign-choose-image = Bild auswählen …
sign-choose-image-title = Signaturbild auswählen
sign-kept-here = Wird nur auf diesem Computer gespeichert.
sign-save = Signatur sichern
sign-need-drawing = Zuerst die Signatur in das Feld zeichnen.
sign-need-name = Zuerst den Namen eingeben.
sign-need-image = Zuerst ein Bild der Signatur auswählen.
sign-no-folder = Auf diesem Computer gibt es keinen Ordner für Signaturen.
sign-cant-keep = Signatur kann nicht gespeichert werden: { $error }
sign-cant-use = { $name } kann nicht verwendet werden: { $error }
redact-drag = Ziehen, um einen Bereich zu markieren
redact-marked = { $count ->
    [one] { $count } Bereich markiert
   *[other] { $count } Bereiche markiert
}
redact-mark-hit = Treffer markieren
redact-mark-hit-help = Aktuellen Suchtreffer markieren
redact-mark-all = Alle { $count } markieren
redact-mark-all-help = Alle Suchtreffer markieren
redact-apply-ellipsis = Schwärzungen anwenden …
redact-confirm = { $count ->
    [one] { $count } Schwärzung anwenden?
   *[other] { $count } Schwärzungen anwenden?
}
redact-about = Der Text, die Bildpixel und die Anmerkungen unter den markierten Bereichen werden entfernt und schwarz überdeckt. Nach dem Sichern sind sie aus der Datei verschwunden; bis dahin holt sie „Widerrufen“ zurück.
redact-apply = Schwärzungen anwenden
form-certified = Dieses Dokument ist zertifiziert: Das Ausfüllen des Formulars kann die Zertifizierung ungültig machen
form-certified-locked = Dieses Dokument ist gegen jede Änderung zertifiziert: Das Ausfüllen des Formulars macht die Zertifizierung ungültig
redact-pictures = Wo sich etwas nicht exakt entfernen lässt, wird dieser Teil der Seite zu einem Bild.
redact-hidden = { $count ->
    [one] Ein Lesezeichen oder eine Dokumenteigenschaft enthält den markierten Text ebenfalls.
   *[other] { $count } Lesezeichen oder Dokumenteigenschaften enthalten den markierten Text ebenfalls.
}
redact-remove-hidden = Auch dort entfernen
redact-not-applied = Nicht angewendet.
redact-not-applied-because = Nicht angewendet: { $error }
redact-unchecked = Nicht angewendet: Das Ergebnis konnte nicht geprüft werden ({ $error }).
redact-left = { $count ->
    [one] Nicht angewendet: { $count } Zeichen unter den Markierungen konnte nicht entfernt werden („{ $sample }“). Der Text ist möglicherweise so gezeichnet, dass die Schwärzungsfunktion ihn noch nicht neu schreiben kann.
   *[other] Nicht angewendet: { $count } Zeichen unter den Markierungen konnten nicht entfernt werden („{ $sample }“). Der Text ist möglicherweise so gezeichnet, dass die Schwärzungsfunktion ihn noch nicht neu schreiben kann.
}
text-cant-set = Nicht setzbar: { $chars } – weder in { $font } noch in den Standardschriften enthalten
text-box-cant-set = Nicht setzbar: { $chars } – in keiner Schrift auf diesem Computer enthalten
text-substituted = Nicht in der eingebetteten Schrift { $font } enthalten: { $chars }; stattdessen in { $other } gesetzt
text-embedded = Schrift { $font } (eingebettet)
text-not-embedded = Schrift { $font } (nicht eingebettet: Leseprogramme zeichnen sie selbst)
text-past-edge = Reicht über den Rand des umgebenden Texts hinaus
text-click-block-mac = Absatz oder Zeile anklicken, um den Text zu ändern, mit ⌥ nur eine Zeile
text-click-block = Absatz oder Zeile anklicken, um den Text zu ändern, mit { $alt } nur eine Zeile
text-line-only = Wird zeilenweise geändert: { $why }
text-split = Vor dieser Zeile teilen
text-join = Mit dem nächsten verbinden
text-wont-fit = Passt nicht in den Platz darunter
text-fit = Einpassen ({ $size } pt)
text-fit-none = Auch ein Zehntel kleiner passt es nicht
text-overlap = Überlappen lassen
text-close-up = Lücke schließen
text-saved-signed = Als Aktualisierung gespeichert
text-saved-signed-about = Die Datei ist signiert, daher bleibt der ersetzte Text in ihrem Verlauf.
ok = OK
saved-at = Gesichert um { $time }
window-title-edited = { $name } — Bearbeitet — { $app }
save-failed = „{ $name }“ konnte nicht gesichert werden
save-failed-about = Die Datei ist unverändert, und die Änderungen sind weiterhin vorhanden (und bleiben erhalten, falls die App beendet wird). Erneut versuchen oder eine Kopie an einem anderen Ort sichern.
recovery-title = Ungesicherte Änderungen wiederherstellen?
recovery-about = Vor dem Sichern dieser Änderungen wurde { $app } beendet. Beim Wiederherstellen werden sie ungesichert geöffnet, um sie zu prüfen, zu widerrufen oder zu sichern; die Dateien bleiben bis zum Sichern unangetastet.
recovery-changes-from = { $count ->
    [one] { $count } Änderung von { $time }
   *[other] { $count } Änderungen von { $time }
}
recovery-restore = Wiederherstellen
recovery-restore-anyway = Trotzdem wiederherstellen
recovery-discard = Verwerfen
recovery-file-changed = Die Datei wurde seitdem auf dem Datenträger geändert. Die Änderungen passen möglicherweise nicht mehr zur Datei.
recovery-file-missing = Die Datei ist nicht mehr vorhanden.
recovery-partial-title = Einige Änderungen konnten nicht wiederhergestellt werden
recovery-failed-title = Die Änderungen konnten nicht wiederhergestellt werden
recovery-reason-page = Seite { $page } ist nicht mehr vorhanden
recovery-reason-gone = eine Notiz, ein Bild, ein Text oder ein Feld, das sie ändern, ist nicht mehr in der Datei
recovery-reason-changed = die Datei wurde seitdem geändert
recovery-reason-unreadable = die Datei lässt sich nicht öffnen
recovery-own-changes = Die Datei { $name } hat eigene Änderungen: diese sichern oder verwerfen, dann die anderen wiederherstellen
recovery-cant = Die Änderungen an { $name } können nicht wiederhergestellt werden: { $error }
recovery-none-apply = Keine der Änderungen lässt sich auf { $name } in der aktuellen Fassung anwenden
recovery-none-apply-because = Keine der Änderungen lässt sich auf { $name } in der aktuellen Fassung anwenden ({ $error })
recovery-some-apply = { $all ->
    [one] { $done } von { $all } Änderung wiederhergestellt: Der Rest lässt sich nicht auf die Datei in ihrer aktuellen Fassung anwenden ({ $error })
   *[other] { $done } von { $all } Änderungen wiederhergestellt: Der Rest lässt sich nicht auf die Datei in ihrer aktuellen Fassung anwenden ({ $error })
}
ocr-preparing = Texterkennung wird vorbereitet (erster Lauf) …
ocr-running = Text wird erkannt …
ocr-failed = Text auf dieser Seite konnte nicht erkannt werden
ocr-models-row-title = Erkennungsmodelle
ocr-models-download = Herunterladen
ocr-models-try-again = Erneut versuchen
ocr-models-ready = Heruntergeladen
ocr-models-percent = { $percent } %
ocr-models-downloading = Texterkennung wird geladen … { $percent } %
ocr-models-failed = Texterkennung konnte nicht heruntergeladen werden: { $reason }. In den Einstellungen erneut versuchen.
ocr-models-row-failed = Download fehlgeschlagen: { $reason }.
ocr-models-offline = keine Internetverbindung
ocr-models-stopped = der Download wurde abgebrochen (curl { $code })
ocr-models-damaged = eine Datei kam beschädigt an
link-not-opened = Nicht geöffnet: { $address }
open-dialog-title = PDF öffnen
key-ctrl = Strg
key-alt = Alt
print-preparing = Druck wird vorbereitet …
print-refused = Dieses Dokument lässt sich nicht drucken
print-unavailable = Drucken ist auf diesem System noch nicht verfügbar; stattdessen als PDF sichern
print-no-dialog = Kein Druckdialog auf diesem Desktop: als PDF sichern und die Datei drucken
print-no-portal = Kein Druckdialog (Desktop-Portal)
print-failed = Drucken fehlgeschlagen
print-failed-about = Drucker prüfen und erneut versuchen oder als PDF sichern
cant-print = { $name } kann nicht gedruckt werden
print-document = Dokument
print-save-title = Als PDF sichern
print-file-name = { $name } (Druck).pdf
print-same-file = Einen anderen Namen wählen: Das ist das Dokument selbst
print-cant-save = { $name } kann nicht als PDF gesichert werden
print-markups = Kommentare und Markierungen
print-as-image = Als Bild drucken
print-on = Ein
print-off = Aus
general = Allgemein
language = Sprache
language-about = Menüs, Schaltflächen und Meldungen der App
language-system = Systemstandard
language-system-is = Systemstandard ({ $name })
cut = Ausschneiden
paste = Einsetzen
learn-spelling = Rechtschreibung lernen
no-guesses = Keine Vorschläge
spellcheck = Rechtschreibprüfung
spellcheck-languages = Sprachen der Rechtschreibprüfung
minimize = Im Dock ablegen
maximize = Maximieren
restore = Wiederherstellen
window-zoom = Zoomen
bring-all-to-front = Alle nach vorne bringen
start-dictation = Diktat starten …
emoji-and-symbols = Emoji & Symbole
about-app = Über { $app }
services = Dienste
hide-app = { $app } ausblenden
hide-others = Andere ausblenden
show-all = Alle einblenden
quit-app = { $app } beenden
more-nested-lines = { $count ->
    [one] { $count } weitere verschachtelte Zeile
   *[other] { $count } weitere verschachtelte Zeilen
}
open-link = Link öffnen
copy-link = Link kopieren
save-image-as = Bild sichern unter …
copy-image = Bild kopieren
copy-image-address = Bildadresse kopieren
sounds = Töne
sounds-play = Töne abspielen
sounds-play-about = Kurze, leise Töne in wenigen Momenten.
sounds-agent = Agent übernimmt oder gibt Kontrolle ab
sounds-agent-about = Aufsteigende Töne, wenn ein Agent in einem Fenster zu arbeiten beginnt; absteigende, wenn er fertig ist oder gestoppt wird.
sounds-beep = Skript-Signaltöne
sounds-beep-about = Der Warnton des Systems, wenn ein Skript eines Dokuments einen Signalton anfordert.
scripts-setting = Dokumentskripte ausführen
scripts-setting-about = Formulare können Eingaben prüfen, Summen berechnen und Fragen stellen. Skripte laufen abgeschottet: Sie erreichen deine Dateien nicht, und vor dem Drucken oder Öffnen eines Links wirst du gefragt.
scripts-off-notice = Dieses Dokument enthält Skripte, und Dokumentskripte sind ausgeschaltet. Manche seiner Felder reagieren daher womöglich nicht.
scripts-stopped-notice = Die Skripte dieses Dokuments sind angehalten. Manche seiner Felder reagieren daher womöglich nicht.
scripts-failed-notice = Die Skripte dieses Dokuments wurden beendet: Eines lief zu lange oder brauchte zu viel Speicher.
scripts-turn-on = Einschalten
script-from = Von den Skripten dieses Dokuments
script-continue = Fortfahren
script-dont-continue = Nicht fortfahren
scripts-stop = Skripte anhalten
script-answer = Deine Antwort
scripts-paused = Dieses Dokument hat zu viele Dialoge geöffnet, daher sind seine Skripte angehalten.
scripts-resume = Fortsetzen
script-link-title = { $host } öffnen?
script-link-about = Die Skripte dieses Dokuments möchten { $link } öffnen.
script-link-refused = Die Skripte dieses Dokuments wollten einen Link öffnen, der keine Web- oder E-Mail-Adresse ist. Er wurde nicht geöffnet.
script-reset-title = Felder des Formulars leeren?
script-reset-about = Die Skripte dieses Dokuments möchten alle Eingaben leeren. Du kannst das widerrufen.
script-reset = Felder leeren
script-submit-refused = Die Skripte dieses Dokuments wollten das Formular an { $host } senden. { $app } sendet keine Formulare, es wurde nichts gesendet.
script-launch-refused = Die Skripte dieses Dokuments wollten eine andere Datei oder App öffnen. Sie wurde nicht geöffnet.
field-invalid = Dieses Feld nimmt die Eingabe nicht an. Ändere sie oder drücke Esc, um zurückzugehen.
shortcuts-title = Tastaturkurzbefehle
shortcuts-search = Kurzbefehle suchen
shortcuts-no-match = Kein Befehl gefunden
shortcuts-reset-all = Alle zurücksetzen
shortcuts-reset-one = Auf Standard zurücksetzen
shortcuts-type = Kurzbefehl eingeben
shortcuts-none = Keiner
shortcuts-row-label = Kurzbefehl für { $command }: { $keys }
shortcuts-set-by-macos = Von macOS festgelegt
shortcuts-click-to-change = Klicken, dann den neuen Kurzbefehl eingeben
shortcuts-hint = { $esc } bricht ab, { $backspace } löscht
shortcuts-swap = Tauschen
shortcuts-bad-key = Einen Buchstaben, eine Ziffer oder eine Funktionstaste verwenden: Diese Taste erzeugt ein Zeichen, das nicht jede Tastatur hat
shortcuts-add-mods-mac = ⌘, ⌃ oder ⌥ hinzufügen
shortcuts-add-mods = { $ctrl } oder { $alt } hinzufügen
shortcuts-taken-system = { $keys } ist vom System belegt ({ $owner })
shortcuts-taken-command = { $keys } gehört zu { $command } ({ $scope }). Tauschen?
shortcuts-moves-around = { $keys } dient zum Bewegen im Fenster (Esc, Tab, F6) und kann kein Kurzbefehl sein.
previous-shortcut = Vorheriger Kurzbefehl
next-shortcut = Nächster Kurzbefehl
show-tab-n = Tab { $n } anzeigen
show-last-tab = Letzten Tab anzeigen
sys-windows-itself = Windows
sys-the-desktop = der Desktop
sys-hide = Ausblenden
sys-minimize-all = Alle minimieren
sys-spotlight = Spotlight
sys-input-sources = Eingabequellen
sys-app-switcher = App-Umschalter
sys-window-switcher = Fensterumschalter
sys-force-quit = Sofort beenden
sys-screenshot = Bildschirmfoto
sys-log-out = Abmelden
sys-lock-screen = Bildschirm sperren
sys-full-screen = Vollbild
sys-dock = Dock
sys-voiceover = VoiceOver
sys-task-switcher = Aufgabenumschalter
sys-windows = Windows
sys-close-window = Fenster schließen
sys-window-menu = Fenstermenü
sys-start = Start
sys-task-manager = Task-Manager
sys-windows-security = Windows-Sicherheit
sys-context-menu = Kontextmenü
sys-system-areas = Systembereiche
sys-unmaximize = Wiederherstellen
sys-move-window = Fenster verschieben
sys-resize-window = Fenstergröße ändern
sys-power-off = Ausschalten
sys-terminal = Terminal
sys-workspaces = Arbeitsbereiche
about-tagline = Ein schneller, kostenloser, nativer PDF-Reader.
about-version = Version { $version }
about-copy-version = Version kopieren
about-copied = Kopiert
about-built-on = { $count ->
    [one] Basiert auf hayro, vello, Rune und einem weiteren Open-Source-Crate.
   *[other] Basiert auf hayro, vello, Rune und { $count } weiteren Open-Source-Crates.
}
about-website = Website
about-source = Quellcode
about-licence = Lizenz
about-acknowledgements = Danksagungen
about-by = von
about-icon = { $app }-Symbol
about-licence-text = { $app } ist freie Software, nach Wahl unter der MIT- oder der Apache-2.0-Lizenz.
about-crates = { $count ->
    [one] Erstellt mit einem Open-Source-Crate unter eigener Lizenz:
   *[other] Erstellt mit { $count } Open-Source-Crates, jeweils unter eigener Lizenz:
}
about-back = Über
check-for-updates = Nach Updates suchen
restart-to-update = Zum Aktualisieren neu starten
updates = Updates
updates-app-version = { $app } { $version }
updates-about = Neue Versionen werden im Hintergrund geladen und beim Neustart installiert.
updates-web-about = Neue Versionen werden im Hintergrund geladen; „Jetzt aktualisieren“ lädt die Seite mit der neuen Version neu und fragt vorher nach ungesicherten Änderungen.
updates-checking = Suche nach Updates …
updates-current = { $app } ist auf dem neuesten Stand.
updates-downloading = Version { $version } wird geladen …
updates-percent = { $percent } %
updates-ready-title = Eine neue Version von { $app } ist bereit
updates-out-title = Eine neue Version von { $app } ist verfügbar
updates-read-only = Version { $version } ist verfügbar. { $app } kann sich an diesem Ort nicht selbst ersetzen: Die neue Version herunterladen und in den Ordner „Programme“ verschieben.
updates-not-installed = Version { $version } ist verfügbar. Diese Kopie wurde nicht mit dem Installationsprogramm von { $app } installiert und kann sich daher nicht selbst ersetzen: Die neue Version herunterladen.
updates-switch = Version { $version } ist die neueste { $channel }-Version. Beim Wechseln wird sie geladen und beim Neustart installiert.
updates-switch-to = Zu { $channel } { $version } wechseln
updates-failed-title = Suche nach Updates fehlgeschlagen
updates-failed = Suche nach Updates fehlgeschlagen: { $error }
updates-web-incomplete = die neue Version wurde nicht vollständig geladen
updates-try-again = Erneut versuchen
updates-source = Diese Kopie wurde aus dem Quellcode erstellt und sucht daher nicht nach Updates.
updates-disabled = Updates sind für diesen Start deaktiviert.
updates-managed = Updates auf diesem Computer werden von der Organisation verwaltet.
update-channel = Update-Kanal
update-channel-about = „Stabil“ erhält getestete Versionen. „Dev“ erhält jede Änderung, sobald sie verfügbar ist – mehrmals täglich.
update-channel-stable = Stabil
update-channel-dev = Dev
update-now = Jetzt aktualisieren
download-update = Update herunterladen
updates-downloading-short = Update wird geladen …
updates-downloading-percent = Wird geladen: { $percent } %
updates-available = Version { $version } ist verfügbar.
updates-ready-quit = Version { $version } wird beim Beenden oder Neustart installiert. Offene Dokumente werden danach wieder geöffnet.
updates-ready-ask = Version { $version } ist bereit. Zum Installieren neu starten; offene Dokumente werden danach wieder geöffnet.
updates-ready-now = Version { $version } wird jetzt installiert. Offene Dokumente werden danach wieder geöffnet.
updates-ready-unsaved = Version { $version } wird installiert, sobald alle Änderungen gesichert sind. Offene Dokumente werden danach wieder geöffnet.
updates-download-auto = Updates automatisch laden
updates-download-auto-about = Ist diese Option deaktiviert, wird eine neue Version nur gemeldet und erst mit „Jetzt aktualisieren“ geladen.
updates-install = Updates installieren
updates-install-about = Nicht gesicherte Änderungen gehen nie verloren: Zuvor wird immer gefragt, ob sie gesichert werden sollen.
updates-install-quit = Beim Beenden oder Neustart
updates-install-ask = Nachfragen
updates-install-now = Sofort, sofern alles gesichert ist
scan-new = Neu vom Scanner …
scan-insert = Vom Scanner einfügen …
scan-row = Scannen
scan-scanner = Scanner
scan-add-address = Über Adresse hinzufügen …
scan-source = Quelle
scan-feeder = Einzug
scan-glass = Vorlagenglas
scan-two-sided = Beidseitig
scan-options = Scanoptionen
scan-button = Scannen
scan-next-page = Nächste Seite scannen
scan-stop = Stoppen
scan-continue = Fortfahren
scan-try-again = Erneut versuchen
scan-done = Fertig
scan-back-sides = Rückseiten scannen
scan-back-sides-hint = Rückseiten? Den Stapel so umdrehen, wie er herauskam.
scan-backs-reversed = Rückseiten umgekehrt
scan-rescan-last = Letzte Seite erneut scannen
scan-looking = Scanner werden gesucht …
scan-connecting = Verbindung wird hergestellt …
scan-warming-up = Wird aufgewärmt …
scan-paper-loaded = Papier eingelegt
scan-feeder-empty = Einzug leer
scan-on-glass = Seite auf das Vorlagenglas legen
scan-next-on-glass = Nächste Seite auf das Vorlagenglas legen
scan-scanning-page = Seite { $page } wird gescannt
scan-size = { $count ->
    [one] Eine Seite · { $size }
   *[other] { $count } Seiten · { $size }
}
scan-none-found = Kein Scanner gefunden
scan-help = Scanner nicht gefunden?
scan-help-title = Scanner nicht gefunden?
scan-help-on = Ist er eingeschaltet und in diesem Netzwerk? Bei einem USB-Scanner: Ist er angeschlossen?
scan-help-driver = Die meisten Netzwerkscanner brauchen keinen Treiber. Dokumentenscanner (ScanSnap, fi, Canon DR) brauchen den des Herstellers.
scan-help-address = Oder ihn über die Adresse auf seinem Bedienfeld oder in der Liste des Routers hinzufügen.
scan-help-looking = Suche läuft weiter: Ein Scanner, der erscheint, wird automatisch ausgewählt.
scan-address-title = Scanneradresse
scan-address-hint = Seine IP-Adresse oder URL, wie sie das Bedienfeld oder der Router anzeigt.
scan-address-add = Hinzufügen
scan-address-failed = Unter dieser Adresse antwortet kein Scanner.
scan-jam = Papierstau. Beheben, die restlichen Blätter wieder einlegen und „Fortfahren“ drücken.
scan-jam-after = Papierstau nach Seite { $page }. Beheben, die restlichen Blätter wieder einlegen und „Fortfahren“ drücken.
scan-double-feed = Nach Seite { $page } wurden möglicherweise zwei Blätter gleichzeitig eingezogen.
scan-cover-open = Die Abdeckung des Scanners ist offen.
scan-no-paper = Der Einzug ist leer.
scan-in-use = Scanner wird von einer anderen Sitzung verwendet ({ $owner }).
scan-busy = Der Scanner ist beschäftigt.
scan-offline = { $name } antwortet nicht.
scan-failed = Scannen gestoppt: { $reason }
scan-count = { $fronts } Vorderseiten, { $backs } Rückseiten: Reihenfolge prüfen.
scan-replaces = Der nächste Scan ersetzt Seite { $page }.
scan-replaces-pages = Der nächste Scan ersetzt die Seiten { $first } und { $last }.
scan-blanks = { $count ->
    [one] Eine leere Seite entfernt
   *[other] { $count } leere Seiten entfernt
}
scan-restore = Wiederherstellen
scan-untitled = Scan { $date } { $time }
scan-saving-waits = { $count ->
    [one] Text wird vor dem Sichern erkannt · noch eine Seite
   *[other] Text wird vor dem Sichern erkannt · noch { $count } Seiten
}
scan-colour = Farbe
scan-colour-auto = Automatisch
scan-colour-colour = Farbe
scan-colour-grey = Graustufen
scan-colour-bw = S/W
scan-paper = Papierformat
scan-paper-auto = Automatisch
scan-paper-a4 = A4
scan-paper-letter = US Letter
scan-paper-legal = US Legal
scan-resolution = Auflösung
scan-dpi = { $dpi } dpi
scan-straighten = Begradigen und zuschneiden
scan-upright = Seiten aufrecht drehen
scan-remove-blank = Leere Seiten entfernen
scan-recognize = Text erkennen
scan-keep-images = Bilder des Scanners behalten
scan-remembered = Für { $name } gemerkt
rescan-pages = { $count ->
    [one] Seite erneut scannen
   *[other] { $count } Seiten erneut scannen
}
insert-after-page = Nach Seite { $page } einfügen
insert-before-page = Vor Seite { $page } einfügen
insert-between = Zwischen { $before } und { $after } einfügen
insert-blank = Leere Seite
insert-file = Aus Datei …
insert-scanner = Vom Scanner …
scope-selected = { $count ->
    [one] Ausgewählte
   *[other] { $count } ausgewählt
}
pages-interleave = Verschachteln
pages-interleave-reversed = Verschachteln (Rückseiten umgekehrt)
pages-deinterleave = Entschachteln
sys-working = In Arbeit
sys-needs-attention = Aufmerksamkeit nötig
sys-unread = Ungelesen
sys-failed = Fehlgeschlagen
sys-loading = Wird geladen
sys-search = Suchen
sys-search-named = { $name } durchsuchen
sys-zoom-to-fit = An Fenster anpassen
key-shift = Umschalt
key-super = Super
key-win = Win
key-space = Leertaste
key-return = Eingabe
key-tab = Tab
key-esc = Esc
key-backspace = Rücktaste
key-delete = Entf
key-insert = Einfg
key-home = Pos1
key-end = Ende
key-page-up = Bild auf
key-page-down = Bild ab
key-left = Nach links
key-right = Nach rechts
key-up = Nach oben
key-down = Nach unten
mobile-open-a-pdf = PDF öffnen
mobile-nothing-to-read = Noch nichts zu lesen
mobile-nothing-to-read-body-scan = PDF öffnen oder ein Papierdokument scannen. Geöffnete Dateien bleiben hier, an der zuletzt gelesenen Seite.
mobile-try-sample = Beispiel ausprobieren
mobile-default-offer = PDFs aus anderen Apps mit { $app } öffnen
mobile-set-up = Einrichten
mobile-recent = Zuletzt verwendet
mobile-scans = Scans
mobile-password-protected = Passwortgeschützt
mobile-settings = Einstellungen
mobile-general = Allgemein
mobile-appearance = Erscheinungsbild
mobile-appearance-system = System
mobile-appearance-light = Hell
mobile-appearance-dark = Dunkel
mobile-theme-colour = Designfarbe
mobile-theme-colour-black-and-white = Schwarz-Weiß
mobile-theme-colour-verdigris = Grünspan
mobile-theme-colour-harbor = Hafen
mobile-theme-colour-lagoon = Lagune
mobile-theme-colour-sage = Salbei
mobile-theme-colour-lavender = Lavendel
mobile-theme-colour-rose = Rose
mobile-theme-colour-clay = Ton
mobile-theme-colour-slate = Schiefer
mobile-theme-colour-heather = Heide
mobile-default-reader = Standard-PDF-Reader
mobile-default-reader-is = { $app } öffnet PDF-Dateien.
mobile-default-reader-other = Eine andere App öffnet PDF-Dateien. In deren Einstellungen die Standardeinstellungen löschen.
mobile-default-reader-ask = Android fragt, welche App PDF-Dateien öffnet.
mobile-reading = Lesen
mobile-dim-pages-dark = Seiten im dunklen Modus abdunkeln
mobile-dim-pages-about = Verringert die Helligkeit von weißem Papier.
mobile-fit = Anpassen
mobile-fit-width-choice = Breite
mobile-fit-page-choice = Seite
mobile-keep-screen-on = Bildschirm eingeschaltet lassen
mobile-saved-signatures = Gespeicherte Signaturen
mobile-signatures-kept = { $count ->
    [one] { $count } auf diesem Gerät gespeichert
   *[other] { $count } auf diesem Gerät gespeichert
}
mobile-no-signatures = Noch keine. Beim Signieren gespeicherte Signaturen erscheinen hier.
mobile-sounds = Töne und Haptik
mobile-play-sounds = Töne abspielen
mobile-play-sounds-about = Kurze, leise Töne. Im Stummmodus sind sie aus.
mobile-sound-page-added = Seite durch automatische Aufnahme hinzugefügt
mobile-sound-page-added-about = Ein sanfter Ton, wenn eine Seite ohne Tippen aufgenommen wird.
mobile-haptics = Haptik
mobile-haptics-about = Spürbares Feedback beim Scannen und Verschieben von Seiten.
mobile-storage = Speicher
mobile-page-images = Seitenbilder und Miniaturansichten
mobile-troubleshooting = Fehlerbehebung
mobile-debug-logs = Debug-Protokolle
mobile-debug-logs-about = Mehr Details im Protokoll, um Probleme zu finden
mobile-share-log = Protokolldatei teilen
mobile-log-empty = Noch nichts protokolliert. Debug-Protokolle aktivieren und erneut versuchen.
mobile-about = Über
mobile-version = Version
mobile-licences = Open-Source-Lizenzen
mobile-licence-text = { $app } ist freie Software, nach Wahl unter der MIT- oder der Apache-2.0-Lizenz.
mobile-crates = { $count ->
    [one] Erstellt mit einem Open-Source-Crate unter eigener Lizenz:
   *[other] Erstellt mit { $count } Open-Source-Crates, jeweils unter eigener Lizenz:
}
mobile-recent-meta = Seite { $page } von { $count }
mobile-page-count = { $count ->
    [one] { $count } Seite
   *[other] { $count } Seiten
}
mobile-just-now = Gerade eben
mobile-remove-recent = Aus „Zuletzt verwendet“ entfernen
mobile-removed-recent = Aus „Zuletzt verwendet“ entfernt
mobile-scan-deleted = Scan gelöscht
mobile-rename = Umbenennen …
mobile-rename-title = Umbenennen
mobile-file-name = Name
mobile-name-empty = Namen eingeben.
mobile-name-characters = Ein Name darf { $chars } nicht enthalten.
mobile-name-taken = Es gibt bereits eine Datei namens „{ $name }“.
mobile-name-taken-title = „{ $name }“ ist bereits vorhanden
mobile-name-taken-about = Ersetzen oder beide behalten?
mobile-replace = Ersetzen
mobile-keep-both = Beide behalten
mobile-cant-rename = Diese Datei kann nicht umbenannt werden
mobile-cant-rename-about = Der Speicherort erlaubt kein Umbenennen. Stattdessen eine Kopie unter neuem Namen sichern.
mobile-remove = Entfernen
mobile-tab-recents = Zuletzt verwendet
mobile-tab-all-pdfs = Alle PDFs
mobile-scans-empty = Dokumente, die du scannst und als PDF speicherst, werden hier aufgeführt.
mobile-clear-search = Suche löschen
mobile-search-results = { $count ->
    [one] { $count } PDF gefunden
   *[other] { $count } PDFs gefunden
}
mobile-all-pdfs-about = Alle PDFs auf diesem Gerät anzeigen oder nur die in einem ausgewählten Ordner.
mobile-all-pdfs-about-ios = iOS zeigt einer App nur die Ordner, die du auswählst. Einen hinzufügen, um seine PDFs hier aufzulisten.
mobile-all-pdfs-list-all = Alle PDFs auflisten
mobile-all-pdfs-add-folder = Ordner hinzufügen
mobile-all-pdfs-folders = Ordner…
mobile-all-pdfs-folders-title = Ordner
mobile-all-pdfs-folders-about = Ihre PDFs werden hier aufgelistet. Wenn du einen Ordner entfernst, wird er nur aus dieser Liste genommen; die Dateien bleiben, wo sie sind.
mobile-all-pdfs-search = PDFs suchen
mobile-all-pdfs-sort = Sortieren
mobile-sort-name = Name
mobile-sort-date = Änderungsdatum
mobile-sort-size = Größe
mobile-sort-folder = Ordner
mobile-sort-ascending = Aufsteigend
mobile-sort-descending = Absteigend
mobile-all-pdfs-none = Keine PDFs gefunden.
mobile-all-pdfs-no-match = Keine PDFs für „{ $query }“ gefunden.
mobile-more = Mehr
mobile-back = Zurück
mobile-search = Suchen
mobile-search-hint = Im Dokument suchen
mobile-close-search = Suche schließen
mobile-previous-match = Vorheriger Treffer
mobile-next-match = Nächster Treffer
mobile-match-count = { $current } von { $count }
mobile-no-matches = Keine Treffer
mobile-replace-toggle = Ersetzen
mobile-replace-with = Ersetzen durch
mobile-replace-match = Ersetzen
mobile-replace-all = Alle ersetzen
mobile-replaced = { $count ->
   *[other] Ersetzt: { $count }
}
mobile-not-replaced = { $count ->
   *[other] Nicht ersetzt: { $count }
}
mobile-show-details = Details zeigen
mobile-replace-skipped-layout = { $count ->
    [one] { $count } Treffer ließ sich nicht ersetzen, ohne das Layout seiner Zeile zu ändern
   *[other] { $count } Treffer ließen sich nicht ersetzen, ohne das Layout ihrer Zeilen zu ändern
}
mobile-replace-skipped-lines = { $count ->
    [one] { $count } Treffer reicht über zwei Zeilen
   *[other] { $count } Treffer reichen über zwei Zeilen
}
mobile-replace-skipped-styles = { $count ->
    [one] { $count } Treffer mischt Textstile
   *[other] { $count } Treffer mischen Textstile
}
mobile-replace-skipped-text = { $count ->
    [one] { $count } Treffer steht in Text, der sich noch nicht bearbeiten lässt
   *[other] { $count } Treffer stehen in Text, der sich noch nicht bearbeiten lässt
}
mobile-replace-skipped-other = { $count ->
    [one] { $count } Treffer ließ sich nicht sauber ersetzen
   *[other] { $count } Treffer ließen sich nicht sauber ersetzen
}
mobile-replace-pages = { $count ->
    [one] Seite { $pages }
   *[other] Seiten { $pages }
}
mobile-replace-menu = Ersetzen …
mobile-searching = Wird gesucht …
mobile-finding = Wird gesucht …
mobile-contents = Inhalt
mobile-pages = Seiten
mobile-outline = Gliederung
mobile-page-of = { $page } / { $count }
mobile-page-of-count = Seite { $page } von { $count }
mobile-page = Seite { $page }
mobile-go-to-page = Gehe zu Seite
mobile-go = Los
mobile-cancel = Abbrechen
mobile-done = Fertig
mobile-ok = OK
mobile-page-number = Seitenzahl, 1 bis { $count }
mobile-share = Teilen
mobile-copy = Kopieren
mobile-opening = „{ $name }“ wird geöffnet …
mobile-cant-open = „{ $name }“ kann nicht geöffnet werden
mobile-cant-open-body = { $reason }. Erneut vom Speicherort öffnen oder eine andere Datei öffnen.
mobile-open-another = Andere Datei öffnen
mobile-gone = Die Datei wurde möglicherweise verschoben oder gelöscht, oder die Quell-App erlaubt keinen Zugriff mehr
mobile-document = Dokument
mobile-error-encrypted = Das Dokument ist so verschlüsselt, dass diese App es nicht öffnen kann.
mobile-error-io = Die Datei konnte nicht gelesen werden.
mobile-error-invalid = Die Datei ist kein PDF, das diese App lesen kann.
mobile-error-other = Beim Lesen ist ein Fehler aufgetreten ({ $error }).
mobile-password-title = „{ $name }“ ist geschützt
mobile-password-body = Zum Öffnen das Passwort eingeben.
mobile-password = Passwort
mobile-password-empty = Passwort eingeben
mobile-password-wrong = Dieses Passwort passt nicht. Bitte erneut versuchen.
mobile-open = Öffnen
mobile-language = Sprache
mobile-dim-pages = Seiten abdunkeln
mobile-matches = Treffer
mobile-show-matches = Alle Treffer zeigen
mobile-from = Aus { $place }
mobile-open-location = Speicherort öffnen
mobile-print = Drucken
mobile-next-page = Nächste Seite
mobile-previous-page = Vorherige Seite
mobile-fit-page = An Seite anpassen
mobile-fit-width = An Breite anpassen
mobile-choose-again = Datei erneut auswählen
mobile-try-again = Erneut versuchen
mobile-moved = Die Datei befindet sich nicht mehr am ursprünglichen Ort. Erneut über „Dateien“ öffnen.
mobile-find = Suchen …
mobile-find-next = Weitersuchen
mobile-find-previous = Vorheriges suchen
mobile-zoom-in = Vergrößern
mobile-zoom-out = Verkleinern
mobile-show-sidebar = Seitenleiste einblenden
mobile-hide-sidebar = Seitenleiste ausblenden
mobile-open-in-new-window = In neuem Fenster öffnen
mobile-look-up = Nachschlagen
mobile-select-all = Alles auswählen
mobile-link-to-page = Link zu Seite { $page }
mobile-link-to-site = Link zu { $site }
mobile-print-dialog = Drucken …
mobile-copy-page-text = Seitentext kopieren
mobile-export-to-word = Nach Word exportieren
mobile-share-pages = Seiten teilen …
mobile-export-to-excel = Nach Excel exportieren
mobile-show-in-files = In „Dateien“ zeigen
mobile-in-folder = In „{ $folder }“
mobile-match-total = { $count ->
    [one] { $count } Treffer
   *[other] { $count } Treffer
}
mobile-open-from-files = Aus „Dateien“ öffnen …
mobile-no-access = Diese App darf die Datei dort möglicherweise nicht mehr lesen. Erneut über „Dateien“ öffnen.
mobile-damaged = Die Datei ist beschädigt oder kein PDF.
mobile-truncated = Die Datei ist unvollständig: Im vorhandenen Teil ist keine ihrer Seiten enthalten.
mobile-highlight = Hervorheben
mobile-underline = Unterstreichen
mobile-strike-through = Durchstreichen
mobile-strike = Durchstreichen
mobile-ink = Freihand
mobile-note = Notiz
mobile-rectangle = Rechteck
mobile-arrow = Pfeil
mobile-text-box = Textfeld
mobile-text-unsupported = Dieser Text enthält Zeichen, die keine Schrift auf diesem Gerät darstellen kann.
mobile-colour = Farbe
mobile-colour-yellow = Gelb
mobile-colour-green = Grün
mobile-colour-blue = Blau
mobile-colour-purple = Violett
mobile-colour-red = Rot
mobile-colour-black = Schwarz
mobile-undo = Widerrufen
mobile-redo = Wiederholen
mobile-edit-text = Text bearbeiten
mobile-delete = Löschen
mobile-search-text-and-commands = Text und Befehle durchsuchen
mobile-commands = Befehle
mobile-add-note = Notiz hinzufügen
mobile-add-text-box = Textfeld hinzufügen
mobile-add-image = Bild hinzufügen …
mobile-rotate-left = Nach links drehen
mobile-rotate-right = Nach rechts drehen
mobile-extract-pages = Seiten extrahieren …
mobile-delete-pages = Seiten löschen
mobile-duplicate-pages = Seiten duplizieren
mobile-page-no-text = Kein Text auf dieser Seite
mobile-text-options = Textoptionen
mobile-text-size = Textgröße
mobile-size-from-system = Die Größe geht von der Textgröße des Systems aus
mobile-serif = Serif
mobile-sans = Sans
mobile-theme-auto = Auto
mobile-sepia = Sepia
mobile-figure-page = Abbildung, Seite { $page }
mobile-table-page = Tabelle, Seite { $page }
mobile-as-text = Als Text
mobile-as-on-page = Wie auf der Seite
mobile-show-on-page = Auf der Seite zeigen
mobile-footnote = Fußnote { $n }
mobile-no-headings = Keine Überschriften gefunden
mobile-reading-mode = Lesemodus
mobile-page-form = Diese Seite ist ein Formular: auf der Seite ausfüllen
mobile-insert-blank-page = Leere Seite einfügen
mobile-stamp = Stempel
mobile-add-stamp = Stempel hinzufügen
mobile-watermark = Wasserzeichen
mobile-stamp-text = Text
mobile-stamp-text-help = { $number }, { $total } und { $file } werden eingesetzt.
mobile-stamp-text-needed = Stempeltext eingeben.
mobile-stamp-position = Position
mobile-at-top-left = Oben links
mobile-at-top = Oben
mobile-at-top-right = Oben rechts
mobile-at-left = Links
mobile-at-centre = Mitte
mobile-at-right = Rechts
mobile-at-bottom-left = Unten links
mobile-at-bottom = Unten
mobile-at-bottom-right = Unten rechts
mobile-stamp-size = Größe
mobile-stamp-opacity = Deckkraft
mobile-stamp-all-pages = Alle Seiten
mobile-stamp-selected-pages = { $count ->
    [one] Ausgewählte Seite
   *[other] { $count } ausgewählte Seiten
}
mobile-stamp-cant-set = Einige dieser Zeichen können nicht gestempelt werden: Die Schrift des Stempels enthält nur westeuropäische Buchstaben.
mobile-go-to-page-number = Gehe zu Seite { $page }
mobile-save = Sichern
mobile-save-copy = Kopie sichern …
mobile-repaired-notice = Diese Datei war beschädigt. { $app } hat sie für die Anzeige repariert; die Datei auf dem Datenträger ist unverändert.
mobile-edited = Bearbeitet
mobile-save-failed = „{ $name }“ konnte nicht gesichert werden
mobile-save-failed-about = Die Datei ist unverändert, und die Änderungen sind weiterhin vorhanden (und bleiben erhalten, falls die App beendet wird). Erneut versuchen oder eine Kopie an einem anderen Ort sichern.
mobile-recovery-banner = Änderungen vom letzten Mal wurden nicht gesichert
mobile-restore = Wiederherstellen
mobile-discard = Verwerfen
mobile-text = Text
mobile-add = Hinzufügen
mobile-recovery-title = Ungesicherte Änderungen wiederherstellen?
mobile-recovery-about = { $count ->
    [one] Eine Änderung wurde vor dem Beenden der App nicht gesichert. Beim Wiederherstellen wird sie ungesichert geöffnet – zum Prüfen, Widerrufen oder Sichern.
   *[other] { $count } Änderungen wurden vor dem Beenden der App nicht gesichert. Beim Wiederherstellen werden sie ungesichert geöffnet – zum Prüfen, Widerrufen oder Sichern.
}
mobile-recovery-restore = Wiederherstellen
mobile-recovery-discard = Verwerfen
mobile-save-read-only = Die Datei kann an ihrem Ort nicht geändert werden. Zum Behalten der Änderungen eine Kopie sichern. Bis dahin bleiben sie hier erhalten.
mobile-leave-anyway = Trotzdem verlassen
mobile-sign = Signieren
mobile-signatures = Signaturen
mobile-sign-new = Neue Signatur
mobile-sign-new-about = Zeichnen, eingeben oder ein Bild davon verwenden. Sie wird so auf der Seite platziert, wie sie hier erscheint.
mobile-sign-draw = Zeichnen
mobile-sign-type = Eingeben
mobile-sign-image = Bild
mobile-sign-here = Hier unterschreiben
mobile-sign-pad = Signaturfeld
mobile-sign-ink = Tinte
mobile-sign-your-name = Name
mobile-sign-image-note = Das Papier wird entfernt; nur die Tinte wird platziert.
mobile-sign-save = Signatur sichern
mobile-sign-need-drawing = Zuerst die Signatur in das Feld zeichnen.
mobile-sign-need-name = Zuerst den Namen eingeben.
mobile-sign-need-image = Zuerst ein Bild der Signatur auswählen.
mobile-sign-delete = Signatur löschen
mobile-clear = Leeren
mobile-sign-kept = Nur auf diesem Gerät gespeichert.
mobile-sign-from-photos = Aus „Fotos“
mobile-sign-from-files = Aus „Dateien“
mobile-signature-n = Signatur { $n }
mobile-delete-signature = Signatur löschen
mobile-kept-on-device = Wird nur auf diesem Gerät gespeichert.
mobile-new-signature = Neue Signatur
mobile-signature-from = Signatur aus
mobile-draw = Zeichnen
mobile-type = Eingeben
mobile-image = Bild
mobile-sign-name = Name
mobile-your-name = Name
mobile-signature-pad = Signaturfeld
mobile-typed-empty = Name als Signatur
mobile-image-empty = Ein Foto oder Scan der Signatur auf hellem Papier
mobile-image-note = Das Papier wird entfernt; nur die Tinte wird platziert.
mobile-choose-image = Bild auswählen …
mobile-save-signature = Signatur sichern
mobile-not-a-picture = Dieses Bild kann nicht gelesen werden. Ein anderes versuchen.
mobile-form-certified = Dieses Dokument ist zertifiziert: Das Ausfüllen des Formulars kann die Zertifizierung ungültig machen
mobile-form-certified-locked = Dieses Dokument ist gegen jede Änderung zertifiziert: Das Ausfüllen des Formulars macht die Zertifizierung ungültig
mobile-previous-field = Vorheriges Feld
mobile-next-field = Nächstes Feld
mobile-choice-other = Andere
mobile-scan-document = Dokument scannen
mobile-scan-pages = Seiten scannen
mobile-scan-new-pdf = Neues PDF in Scans
mobile-scan-after-page = Nach Seite { $page } · { $name }
mobile-close = Schließen
mobile-torch = Taschenlampe
mobile-capture-page = Seite aufnehmen
mobile-auto = Auto
mobile-auto-capture = Automatische Aufnahme
mobile-on = Ein
mobile-off = Aus
mobile-line-up-page = Seite ausrichten
mobile-hold-steady = Ruhig halten
mobile-page-found = Seite erkannt
mobile-move-closer = Näher herangehen
mobile-pages-captured = { $count ->
    [one] { $count } Seite aufgenommen
   *[other] { $count } Seiten aufgenommen
}
mobile-keep-scanning = Weiter scannen
mobile-crop = Zuschneiden
mobile-rotate = Drehen
mobile-retake = Neu aufnehmen
mobile-text-mode = Text
mobile-colour-mode = Farbe
mobile-add-pages = { $count ->
    [one] { $count } Seite zu { $name } hinzufügen
   *[other] { $count } Seiten zu { $name } hinzufügen
}
mobile-save-as-pdf = Als PDF sichern
mobile-scanned-page = Seite { $page }, gescannt, { $size }
mobile-reset = Zurücksetzen
mobile-pages-added = { $count ->
    [one] { $count } Seite hinzugefügt
   *[other] { $count } Seiten hinzugefügt
}
mobile-unfinished-scan = Unfertiger Scan
mobile-scan-for = { $count ->
    [one] { $count } Seite für { $name }
   *[other] { $count } Seiten für { $name }
}
mobile-resume-scan = Scan fortsetzen
mobile-camera-off = Kamerazugriff ist deaktiviert. In den Einstellungen aktivieren.
mobile-open-settings = Einstellungen öffnen
mobile-camera-failed = Kamera konnte nicht verwendet werden. Erneut versuchen.
mobile-scan-not-saved = { $count ->
    [one] Sichern fehlgeschlagen. Die Seite bleibt erhalten.
   *[other] Sichern fehlgeschlagen. Die { $count } Seiten bleiben erhalten.
}
mobile-getting-ocr = Texterkennung wird geladen · { $percent } %
mobile-scan-untitled = Scan { $date } { $time }
mobile-page-not-kept = Diese Seite konnte nicht gespeichert werden. Speicherplatz freigeben und die Seite erneut aufnehmen.
mobile-camera-usage = Zum Scannen von Seiten in PDFs. Die Fotos bleiben in der App.
mobile-corner-top-left = Ecke oben links
mobile-corner-top-right = Ecke oben rechts
mobile-corner-bottom-right = Ecke unten rechts
mobile-corner-bottom-left = Ecke unten links
mobile-scan-write-failed = Speichern fehlgeschlagen. Speicherplatz auf dem Gerät prüfen und erneut versuchen.

## Agents working in the window (OpenCode, and other apps through MCP).

agents-undo-title = Widerrufen ({ $agent }): { $label }
agents-working = { $agent } arbeitet in { $document }
agents-stopped = { $agent } wurde gestoppt. Die Änderungen bleiben erhalten.
agents-stop = Stoppen
agents-resume = Fortsetzen
agents-undo-changes = Änderungen widerrufen
agents-step-reading = Liest
agents-step-marking = Markiert
agents-step-redacting = Schwärzt
agents-step-turning = Dreht Seiten
agents-step-arranging = Ordnet Seiten
agents-step-writing = Schreibt
agents-in-document = Arbeitet in { $document }
agents-waiting-password = Wartet auf das Passwort
agents-stopped-step = Gestoppt
agents-failed = Nicht abgeschlossen
agents-dismiss = Ausblenden
agents-said = { $agent }: { $step }
agents-section = Agenten
agents-opencode = OpenCode
agents-beta = Beta
agents-opencode-about = Den Agenten von OpenCode in diesem Fenster arbeiten lassen: öffnen, lesen, auf Stellen hinweisen, hervorheben und sichern. Alles, was er tut, ist sichtbar und lässt sich stoppen.
agents-opencode-connected = Verbunden. Der Agent von OpenCode kann in diesem Fenster arbeiten.
agents-opencode-not-running = Verbunden. OpenCode wird nicht ausgeführt. Sobald es startet, kann sein Agent hier arbeiten.
agents-opencode-too-old = Diese OpenCode-Version ({ $version }) kann sich noch nicht mit Apps verbinden. Ein Update auf 2.3.1 oder neuer ist erforderlich.
agents-opencode-not-installed = OpenCode ist nicht installiert. Damit kann sein Agent in diesem Fenster mit PDFs arbeiten.
agents-opencode-not-ours = Die von OpenCode registrierte Adresse gehört nicht zu einem OpenCode, das unter dem aktuellen Benutzer ausgeführt wird. Daher wird nichts dorthin gesendet.
agents-connect = Verbinden
agents-disconnect = Trennen
agents-get-opencode = OpenCode laden
agents-update-opencode = OpenCode aktualisieren
agents-local = Andere Apps
agents-local-switch = Anderen Apps die Steuerung von { $app } erlauben (MCP)
agents-local-about = Anderen Apps die Steuerung von { $app } erlauben (MCP): Claude, Cursor, Codex und andere starten die App als Server. Einrichtung über „Einrichtung kopieren“.
agents-local-connected = Verbundene Apps: { $count }
agents-copy-setup = Einrichtung kopieren
agents-copy-claude = Für Claude Desktop
agents-copy-cursor = Für Cursor
agents-copy-codex = Für Codex
agents-copy-json = Als JSON
agents-working-now = { $agent } arbeitet gerade.
agents-local-off-error = Der MCP-Server von { $app } ist deaktiviert. In den Einstellungen von { $app } unter „Agenten“ die Option „Anderen Apps die Steuerung von { $app } erlauben“ aktivieren und dann erneut versuchen.
agents-local-not-listening = { $app } hat seinen MCP-Server nicht rechtzeitig gestartet. { $app } öffnen, die Einstellungen unter „Agenten“ prüfen und dann erneut versuchen.
agents-offer-title = { $app } mit OpenCode verwenden
agents-offer-about = OpenCode ist auf diesem Computer installiert. Nach dem Verbinden kann sein Agent PDFs in diesem Fenster öffnen, lesen und hervorheben – alles lässt sich dabei mitverfolgen.
agents-stop-menu = Agent stoppen
agents-resume-menu = Agent fortsetzen
setup-title = Setup von { $name }
setup-tagline = Ein schneller PDF-Reader
desktop-generic-name = PDF-Reader
setup-install = Installieren
setup-uninstall = Deinstallieren
setup-try-again = Erneut versuchen
setup-close = Schließen
setup-closing = { $name } wird beendet …
setup-installing = Wird installiert … { $percent } %
setup-finishing = { $name } wird vorbereitet …
setup-checking = Windows prüft { $name } (nur dieses eine Mal) …
setup-removing = { $name } wird entfernt …
setup-uninstall-note = Einstellungen und Dokumente bleiben erhalten.
setup-removed = { $name } wurde entfernt. Die Einstellungen bleiben erhalten.
setup-still-running = { $name } ist noch geöffnet. Die App beenden und erneut versuchen.
setup-empty = Dieses Setup enthält keine App. Erneut herunterladen.
setup-failed = Installation fehlgeschlagen: { $reason }
setup-remove-failed = Entfernen fehlgeschlagen: { $reason }
default-app = Standard-PDF-Reader
default-app-is = { $name } öffnet PDF-Dateien.
default-app-other = Eine andere App öffnet PDF-Dateien.
default-app-other-windows = Eine andere App öffnet PDF-Dateien. Unter Windows lässt sich das nur manuell in den Einstellungen ändern.
default-app-set = Als Standard festlegen
default-app-choose = Unter „Standard-Apps“ { $name } für .pdf-Dateien auswählen.
default-app-failed = { $name } konnte nicht als PDF-Reader festgelegt werden: { $reason }
default-app-toast = PDFs mit { $name } öffnen
default-app-toast-about = PDF-Dateien werden jetzt in einer anderen App geöffnet.
ocr-models = Texterkennung
ocr-models-about = Liest Scans besser. 31 MB, werden bei Bedarf heruntergeladen.
all-commands = Alle Befehle …
mark-up = Markieren
draw = Zeichnen
text-box = Text
add-text-box = Textfeld hinzufügen
add-note = Notiz hinzufügen
more = Mehr
more-add = Hinzufügen
more-document = Dokument
tool-options = Optionen für { $name }
pen = Stift
show-tool-labels = Werkzeugnamen anzeigen
search-commands = Befehle suchen
no-commands = Kein Befehl gefunden
rotate = Drehen
tools-add-help = In die Werkzeugleiste ziehen oder klicken, um { $name } hinzuzufügen
tools-customize-note = Werkzeuge in die Werkzeugleiste ziehen oder heraus.
pages-selected = { $count ->
    [one] { $count } Seite
   *[other] { $count } Seiten
}
mobile-manual = Manuell
mobile-scan-page-added = Seite { $page } hinzugefügt
mobile-move-left = Nach links
mobile-move-right = Nach rechts
mobile-delete-page = Seite löschen
mobile-straightening = Wird begradigt …
mobile-scan-size = { $size } · durchsuchbar
mobile-scan-size-unsearchable = { $size } · nicht durchsuchbar
mobile-scan-unread = Die Texterkennung konnte nicht geladen werden, daher ist dieser Scan nicht durchsuchbar. Bitte mit dem Internet verbinden und erneut versuchen.
mobile-colour-mode-label = Farbmodus
mobile-tip-dark = Mehr Licht hilft
mobile-tip-dark-action = Licht einschalten
mobile-tip-dark-no-torch = Mehr Licht suchen
mobile-tip-moving = Telefon ruhig halten
mobile-tip-contrast = Dunkleren Untergrund probieren
mobile-tip-partial = Etwas zurückgehen
agents-opencode-server-old = OpenCode ist aktualisiert ({ $installed }), aber sein Hintergrundserver führt noch die alte Version ({ $running }) aus. Zum Verbinden den Server neu starten; offene OpenCode-Sitzungen werden wieder verbunden.
agents-restart-server = OpenCode-Server neu starten
agents-updating-opencode = OpenCode wird aktualisiert …
agents-restarting-server = OpenCode-Server wird neu gestartet …
agents-update-failed = OpenCode konnte nicht aktualisiert werden: { $reason }
agents-restart-failed = Der OpenCode-Server konnte nicht neu gestartet werden: { $reason }

mobile-pen = Stift
mobile-highlight-hint = Zum Hervorheben über den Text ziehen
mobile-note-hint = Tippen, wo die Notiz hin soll
mobile-text-box-hint = Tippen, wo der Text hin soll
mobile-nothing-to-undo = Nichts zum Widerrufen
mobile-text-line-only = Wird zeilenweise geändert: { $why }
mobile-text-one-line = Nur eine Zeile bearbeiten
mobile-text-split = Vor dieser Zeile teilen
mobile-text-join = Mit dem nächsten verbinden
mobile-text-wont-fit = Passt nicht in den Platz darunter
mobile-text-fit = Einpassen ({ $size } pt)
mobile-text-fit-none = Auch ein Zehntel kleiner passt es nicht
mobile-text-overlap = Überlappen lassen
mobile-text-close-up = Lücke schließen
mobile-text-saved-signed = Als Aktualisierung gespeichert
mobile-text-saved-signed-about = Die Datei ist signiert, daher bleibt der ersetzte Text in ihrem Verlauf.
mobile-text-not-editable = Dieser Text kann nicht bearbeitet werden
mobile-text-substituted = { $count ->
    [one] { $count } Zeichen fehlt in { $font }: Es wird in { $other } gesetzt
   *[other] { $count } Zeichen fehlen in { $font }: Sie werden in { $other } gesetzt
}
mobile-text-cant-set = { $count ->
    [one] { $count } Zeichen kann nicht gesetzt werden: Weder { $font } noch die Standardschriften enthalten es
   *[other] { $count } Zeichen können nicht gesetzt werden: Weder { $font } noch die Standardschriften enthalten sie
}
mobile-select = Auswählen
mobile-select-pages = Seiten auswählen
mobile-insert-after-page = Nach Seite { $page } einfügen
mobile-blank-page = Leere Seite
mobile-insert-file = Aus Datei …
mobile-select-page-range = Seiten { $from }–{ $to } auswählen
mobile-select-one-page = Seite { $page } auswählen
mobile-extract = Extrahieren
mobile-extract-more = Extrahieren…
mobile-extracted-name = { $count ->
    [one] { $name }, Seite { $pages }
   *[other] { $name }, Seiten { $pages }
}
mobile-extracted = „{ $name }“ gesichert
mobile-keep-one-page = Ein Dokument behält mindestens eine Seite
mobile-couldnt-change-pages = Die Seiten konnten nicht geändert werden
mobile-couldnt-delete-pages = Es können nicht alle Seiten gelöscht werden
mobile-couldnt-add-file = „{ $name }“ konnte nicht hinzugefügt werden
mobile-couldnt-save-pages = Die Seiten konnten nicht gesichert werden
mobile-couldnt-share-pages = Die Seiten konnten nicht geteilt werden
mobile-couldnt-export = Das Dokument konnte nicht exportiert werden
mobile-couldnt-keep-text-box = Das Textfeld konnte nicht behalten werden
mobile-as-it-was = Das Dokument ist unverändert. Erneut versuchen.
mobile-tool-options = Optionen für { $name }
mobile-restored-first = Die Änderungen vom letzten Mal sind wieder da. Bitte erneut versuchen.
mobile-restored-first-title = Änderungen vom letzten Mal behalten?
mobile-keep-changes = Änderungen behalten
mobile-discard-changes = Änderungen verwerfen
mobile-insert-failed = Seiten aus „{ $name }“ konnten nicht hinzugefügt werden
mobile-details = Details

reading-mode = Lesemodus
reading-bigger = Größerer Text
reading-smaller = Kleinerer Text
reading-read = Lesen
reading-text-and-theme = Textgröße und Design
reading-points = { $size } pt
reading-serif = Serif
reading-sans = Serifenlos
reading-face = Schrift
reading-theme = Design
reading-theme-auto = Automatisch
reading-theme-light = Hell
reading-theme-sepia = Sepia
reading-theme-dark = Dunkel
theme-colour = Designfarbe
theme-colour-about = Primäre Schaltflächen, Schalter und Kontrollkästchen sowie Fokus, Auswahl, aktuelle Seite und aktives Werkzeug in dieser Farbe.
theme-colour-named = Designfarbe: { $colour }
theme-colour-black-and-white = Schwarz-Weiß
theme-colour-verdigris = Grünspan
theme-colour-harbor = Hafen
theme-colour-lagoon = Lagune
theme-colour-sage = Salbei
theme-colour-lavender = Lavendel
theme-colour-rose = Rose
theme-colour-clay = Ton
theme-colour-slate = Schiefer
theme-colour-heather = Heide
reading-figure-page = Abbildung, Seite { $page }
reading-table-page = Tabelle, Seite { $page }
reading-footnote = Fußnote { $mark }
reading-show-on-page = Auf der Seite zeigen
reading-page-form = Diese Seite ist ein Formular: auf der Seite ausfüllen
reading-page-no-text = Kein Text auf dieser Seite
reading-as-text = Als Text
reading-as-on-page = Wie auf der Seite
reading-contents = Inhalt
reading-no-headings = Keine Überschriften gefunden
reading-finding-headings = Überschriften werden gesucht
mobile-export = Exportieren
mobile-export-menu = Exportieren …
mobile-export-word = Word
mobile-export-word-about = Überschriften, Listen, Tabellen und Abbildungen, bereit zum Bearbeiten.
mobile-export-excel = Excel
mobile-export-excel-about = Jede Tabelle auf einem eigenen Blatt.
mobile-save-to-files = In Dateien sichern …
mobile-exporting = Wird exportiert …
mobile-export-failed = Export fehlgeschlagen: { $error }
mobile-export-cant-write = Export fehlgeschlagen: Die Datei konnte nicht geschrieben werden.
mobile-export-no-tables = In diesem Dokument wurden keine Tabellen gefunden.
mobile-open-image = Bild öffnen
mobile-image-position = Bild { $n } von { $count } · Seite { $page }
mobile-image-next = Nächstes Bild
mobile-image-previous = Vorheriges Bild
mobile-image-save = Bild sichern …
mobile-image-copy = Bild kopieren
mobile-image-file-name = { $name } Bild { $n }
mobile-image-copied = Kopiert
mobile-image-save-failed = Das Bild konnte nicht gesichert werden

settings-file = Einstellungsdatei
settings-file-about = Deine Einstellungen und Kurzbefehle in einer Datei, die du bearbeiten, sichern oder auf einen anderen Computer kopieren kannst.
settings-file-import = Importieren …
settings-file-export = Exportieren …
settings-file-import-title = Einstellungen importieren
settings-file-export-title = Einstellungen exportieren
settings-file-import-failed = { $file } lässt sich nicht lesen ({ $why }), daher wurde nichts importiert.
settings-file-export-failed = Die Einstellungen lassen sich nicht exportieren: { $why }
settings-file-no-folder = Dieser Computer hat keinen Ordner für Einstellungen.
settings-storage-unavailable = Einstellungen werden nicht gespeichert
settings-storage-unavailable-about = Der Browserspeicher ist voll oder deaktiviert. Änderungen bleiben bis zum Schließen dieses Tabs erhalten; exportieren Sie die Einstellungen, um eine Kopie zu behalten.
settings-file-broken = { $file } lässt sich nicht lesen ({ $why }). Bis das behoben ist, gelten die Standardwerte und Änderungen werden nicht gesichert.
settings-file-version = { $file } hat Version { $version }; diese Version der App liest Version 1.
settings-file-unknown = { $key } ist keine Einstellung; der Eintrag bleibt, wie er ist.
settings-file-not-number = { $key } sollte eine ganze Zahl sein; der Eintrag wird ignoriert.
settings-file-not-text = { $key } sollte Text in Anführungszeichen sein; der Eintrag wird ignoriert.
settings-file-not-switch = { $key } sollte true oder false sein; der Eintrag wird ignoriert.
settings-file-not-list = { $key } sollte eine Liste von Texten in Anführungszeichen sein; der Eintrag wird ignoriert.
settings-file-not-shortcut = { $key }: „{ $keys }“ ist kein Kurzbefehl; der Eintrag wird ignoriert.
settings-file-not-command = { $key } ist kein Befehl; der Eintrag bleibt, wie er ist.

scope-field = Textfelder
scope-menu = Menüs und Popover
scope-modal = Dialoge und Einstellungen
scope-selection = Auswahl und Seitenleiste
scope-tool = Werkzeuge
scope-document = Dokument
scope-global = Allgemein
sys-help = Hilfe
sys-spaces = Schreibtische
sys-mission-control = Mission Control
sys-keyboard-access = Tastaturnavigation
sys-unicode-input = Unicode-Eingabe
scroll-up = Nach oben scrollen
scroll-down = Nach unten scrollen
scroll-left = Nach links scrollen
scroll-right = Nach rechts scrollen
previous-screen = Vorheriger Bildschirm
next-screen = Nächster Bildschirm
next-screen-or-pan = Nächster Bildschirm, gehalten verschieben
first-page = Erste Seite
last-page = Letzte Seite
page-above = Seite darüber
page-below = Seite darunter
page-left = Seite links
page-right = Seite rechts
open-the-page = Zur Seite gehen
select-page-before = Vorherige Seite auswählen
select-page-after = Nächste Seite auswählen
add-page-before = Vorherige Seite hinzufügen
add-page-after = Nächste Seite hinzufügen
select-all-pages = Alle Seiten auswählen
fold-or-parent = Einklappen oder zum übergeordneten Eintrag
unfold-or-child = Ausklappen oder zum ersten Untereintrag
fold-all-inside = Alles darin einklappen
unfold-all-inside = Alles darin ausklappen
delete-selected = Auswahl löschen
remove-last-mark = Letzte Markierung entfernen
previous-choice = Vorherige Auswahl
next-choice = Nächste Auswahl
choose = Auswählen
first-match = Zum ersten Treffer
finish-editing = Bearbeitung beenden
next-field = Nächstes Feld
previous-field = Vorheriges Feld
press-field = Feld betätigen
previous-command = Vorheriger Befehl
next-command = Nächster Befehl
run-command = Befehl ausführen
previous-settings-page = Vorherige Einstellungsseite
next-settings-page = Nächste Einstellungsseite
remove-tool = Werkzeug entfernen
move-tool-left = Werkzeug nach links
move-tool-right = Werkzeug nach rechts
stop-scanning = Scannen beenden
close-about = Über schließen
previous-page = Vorherige Seite
next-page = Nächste Seite
rescan-selected-pages = Ausgewählte Seiten neu scannen

scope-image-viewer = Bildbetrachter
reading-open-image = Bild öffnen
image-left = Bild links
image-right = Bild rechts
image-next = Nächstes Bild
image-previous = Vorheriges Bild
image-first = Erstes Bild
image-last = Letztes Bild
image-fit = Bild einpassen
image-save = Bild sichern …
image-copy = Bild kopieren
image-position = Bild { $n } von { $count } · Seite { $page }
image-file-name = { $name } Bild { $n }
image-saved = Gesichert
image-copied = Kopiert
image-save-failed = Das Bild konnte nicht gesichert werden
shortcuts-or = oder
shortcuts-altgr = Strg+Alt tippt auf vielen Tastaturen Zeichen (AltGr): nimm Strg+Umschalt oder Alt allein.
shortcuts-option-types = ⌥ allein tippt ein Zeichen: füge ⌘ oder ⌃ hinzu.
shortcuts-set-by-windows = Von Windows festgelegt
swap-shortcuts = Kurzbefehle tauschen
selection-menu = Menü der Auswahl zeigen

suggested-outline = Vorgeschlagene Gliederung
suggested-outline-entries = { $count ->
    [one] { $count } Eintrag
   *[other] { $count } Einträge
}
suggested-outline-kept = { $count ->
    [one] { $kept } von { $count } Eintrag
   *[other] { $kept } von { $count } Einträgen
}
outline-source = Erstellt aus
outline-source-headings = Überschriften
outline-source-contents = Inhalt
outline-replaces = Ersetzt die aktuelle Gliederung ({ $count })
use-outline = Gliederung übernehmen
outline-none-kept = Keine Einträge ausgewählt.
keep-all-entries = Alle Einträge auswählen
outline-replaced = Gliederung ersetzt.
outline-added = Gliederung hinzugefügt.
notes = Notizen
next-note = Nächste Notiz
previous-note = Vorherige Notiz
show-notes = Notizen einblenden
search-notes = Notizen durchsuchen
notes-empty = Notizen, die du hinzufügst, erscheinen hier.
notes-no-match = Keine Notiz passt zu „{ $query }“.
clear-search = Suche leeren
note-replies = { $count ->
    [one] { $count } Antwort
   *[other] { $count } Antworten
}
note-marker = Notiz: { $text }
comment-marker = Kommentar zu „{ $quote }“: { $text }
mobile-notes = Notizen
mobile-show-notes = Notizen einblenden
mobile-search-notes = Notizen durchsuchen
mobile-notes-empty = Notizen, die du hinzufügst, erscheinen hier.
mobile-notes-no-match = Keine Notiz passt zu „{ $query }“.
mobile-note-replies = { $count ->
    [one] { $count } Antwort
   *[other] { $count } Antworten
}
mobile-note-marker = Notiz: { $text }
mobile-comment-marker = Kommentar zu „{ $quote }“: { $text }
stamps = Stempel
stamps-help = Einen Stempel auf die Seite setzen
stamps-library = Stempel
stamps-standard = Standard
stamps-mine = Eigene
stamps-new = Neuer Stempel …
stamps-click-where = Klicken, um den Stempel zu platzieren, oder Eingabetaste für die Seitenmitte drücken
stamps-named = Stempel: { $words }
stamps-place = Auf einer Seite platzieren
stamp-approved = Genehmigt
stamp-rejected = Abgelehnt
stamp-draft = Entwurf
stamp-final = Endgültig
stamp-confidential = Vertraulich
stamp-received = Erhalten
stamp-reviewed = Geprüft
stamp-for-comment = Zur Stellungnahme
stamps-new-title = Neuer Stempel
stamps-new-about = Text mit Datum, Name oder Seite, die beim Platzieren eingesetzt werden, oder ein Bild wie ein Firmensiegel.
stamps-from = Stempel aus
stamps-text = Text
stamps-image = Bild
stamps-words = Beschriftung
stamps-words-empty = Bezahlt
stamps-add = Hinzufügen
stamps-field-date = Datum
stamps-field-name = Name
stamps-field-page = Seite
stamps-border = Rahmen
stamps-border-none = Keiner
stamps-border-box = Einfach
stamps-border-double = Doppelt
stamps-choose-file = Datei auswählen …
stamps-choose-title = Stempelbild auswählen
stamps-background = Hintergrund
stamps-background-remove = Entfernen
stamps-background-keep = Beibehalten
stamps-opacity = Deckkraft
stamps-name = Name
stamps-image-empty = Eine PNG-, JPEG- oder PDF-Seite oder ein kopiertes Bild
stamps-save = Stempel sichern
stamps-need-words = Zuerst die Beschriftung des Stempels eingeben.
stamps-need-image = Zuerst ein Bild auswählen oder einsetzen.
stamps-no-image = In der Zwischenablage ist kein Bild.
stamps-cant-use = { $name } kann nicht verwendet werden: { $error }
stamps-cant-keep = Stempel kann nicht gespeichert werden: { $error }
stamps-turn = 90° drehen
stamps-opacity-menu = Deckkraft …
stamps-save-mine = In eigenen Stempeln sichern
stamps-saved = In eigenen Stempeln gesichert.
stamps-settings = Stempel
stamps-your-name = Name
stamps-your-name-about = Standardstempel tragen ihn zusammen mit dem Datum.
stamps-file = Eigene Stempel
stamps-file-about = In einer Datei speichern, um sie auf einem anderen Computer oder Telefon zu verwenden.
stamps-export = Exportieren …
stamps-import = Importieren …
stamps-export-title = Eigene Stempel exportieren
stamps-import-title = Stempel importieren
stamps-file-filter = Stempel
stamps-exported = Eigene Stempel wurden in { $name } gespeichert.
stamps-imported = { $count ->
    [one] Ein Stempel importiert.
   *[other] { $count } Stempel importiert.
}
stamps-cant-file = Das ist nicht möglich: { $error }
picked-grow = Ausgewählten Stempel vergrößern
picked-shrink = Ausgewählten Stempel verkleinern
stamps-turn-right = Stempel um 15° im Uhrzeigersinn drehen
stamps-turn-left = Stempel um 15° gegen den Uhrzeigersinn drehen
stamps-place-middle = Stempel in der Seitenmitte platzieren
mobile-stamps = Stempel
mobile-stamps-title = Stempel
mobile-stamps-mine = Deine Stempel
mobile-stamps-standard = Standard
mobile-stamps-new = Neu
mobile-stamps-new-from = Neuer Stempel aus
mobile-stamps-photos = Fotos
mobile-stamps-camera = Kamera
mobile-stamps-files = Dateien
mobile-stamps-paste = Einsetzen
mobile-stamps-text = Text
mobile-stamps-new-title = Neuer Stempel
mobile-stamps-words = Wortlaut
mobile-stamps-words-empty = Bezahlt
mobile-stamps-add = Hinzufügen
mobile-stamps-field-date = Datum
mobile-stamps-field-name = Name
mobile-stamps-field-page = Seite
mobile-stamps-border = Rahmen
mobile-stamps-border-none = Ohne
mobile-stamps-border-box = Kasten
mobile-stamps-border-double = Doppelt
mobile-stamps-name = Name
mobile-stamps-save = Stempel speichern
mobile-stamps-need-words = Gib zuerst den Wortlaut des Stempels ein.
mobile-stamps-no-image = Kein Bild zum Einsetzen vorhanden.
mobile-stamps-cant-use = Bild nicht verwendbar: { $error }
mobile-stamps-delete = Stempel löschen
mobile-stamp-approved = Genehmigt
mobile-stamp-rejected = Abgelehnt
mobile-stamp-draft = Entwurf
mobile-stamp-final = Endgültig
mobile-stamp-confidential = Vertraulich
mobile-stamp-received = Erhalten
mobile-stamp-reviewed = Geprüft
mobile-stamp-for-comment = Zur Stellungnahme
mobile-stamps-named = Stempel: { $words }
mobile-stamps-turn = 90° drehen
mobile-stamps-turn-right = Im Uhrzeigersinn drehen
mobile-stamps-turn-left = Gegen den Uhrzeigersinn drehen
mobile-stamps-opacity = Deckkraft
mobile-stamps-save-mine = In meinen Stempeln speichern
mobile-stamps-saved = In deinen Stempeln gespeichert
mobile-stamps-move-up = Nach oben
mobile-stamps-move-down = Nach unten
mobile-stamps-bigger = Vergrößern
mobile-stamps-smaller = Verkleinern
mobile-stamps-settings = Stempel
mobile-stamps-your-name-about = Standardstempel zeigen ihn mit dem Datum.
mobile-stamps-export = Stempel exportieren
mobile-stamps-import = Stempel importieren
mobile-stamps-imported = { $count ->
    [one] Ein Stempel importiert.
   *[other] { $count } Stempel importiert.
}
mobile-stamps-cant-file = Nicht möglich: { $error }
mobile-clean-margin = Rand bereinigen
mobile-thumb-over-text = Daumen verdeckt möglicherweise Text
mobile-brush = Pinsel
mobile-apply = Anwenden
mobile-text-protected = Text geschützt · 0 Tintenpixel berührt
mobile-reduce-file-size = Dateigröße reduzieren …
mobile-reduce-title = Dateigröße reduzieren
mobile-reduce-lossless = Verlustfrei
mobile-reduce-balanced = Ausgewogen
mobile-reduce-smallest = Kleinste
mobile-reduce-compression = Komprimierung
mobile-reduce-lossless-about = Streams werden gepackt und neu komprimiert; die Seiten sehen genau gleich aus.
mobile-reduce-balanced-about = Außerdem: Bilder mit mehr als 150 dpi werden verkleinert und als JPEG gespeichert, gut zum Lesen und Drucken.
mobile-reduce-smallest-about = Außerdem: Bilder mit mehr als 72 dpi werden verkleinert und als JPEG mit geringerer Qualität gespeichert, für den Bildschirm.
mobile-reduce-working = Die Größe wird ermittelt …
mobile-reduce-cant = Komprimierung nicht möglich: { $error }
mobile-reduce-no-smaller = Aktuell { $size }; Komprimieren würde es nicht kleiner machen.
mobile-reduce-smaller = Von { $before } auf { $after }, { $percent } % kleiner
mobile-reduce-target = Zielgröße
mobile-reduce-target-about = Die feinste Kopie, die unter die gewählte Größe passt: Bilder werden nur so weit wie nötig verkleinert und als JPEG gesichert, nie unter 72 dpi.
mobile-reduce-target-sizes = Höchstgröße
mobile-reduce-target-other = Andere
mobile-reduce-target-invalid = Eine Größe wie 2 MB oder 500 KB eingeben
mobile-reduce-target-met = Von { $before } auf { $after }, { $percent } % kleiner, unter { $target }
mobile-reduce-target-already = Aktuell { $size }; schon unter { $target }.
mobile-reduce-target-missed = Die kleinste lesbare Kopie hat { $after }, noch über { $target }
mobile-reduce-signed = Das Reduzieren entfernt die digitale Signatur; „Kopie sichern“ behält die signierte Datei.
mobile-reduce-unsaved-kept = Ungesicherte Änderungen werden mit der Kopie gesichert.
mobile-reduce-save-copy = Kopie sichern …
mobile-reduce-file-name = { $name } (reduziert).pdf
mobile-reduce-replace = Original ersetzen …
mobile-reduce-replace-question = „{ $name }“ durch die kleinere Kopie ersetzen?
mobile-reduce-replace-button = „{ $name }“ ersetzen
mobile-reduce-size-mb = { $size } MB
mobile-reduce-size-kb = { $size } KB
mobile-media-play = Abspielen
mobile-media-pause = Pausieren
mobile-media-mute = Ton aus
mobile-media-unmute = Ton ein
mobile-media-fullscreen = Vollbild
mobile-media-exit-fullscreen = Vollbild beenden
mobile-media-close = Schließen
mobile-media-video = Video
mobile-media-audio = Audio
mobile-media-share = Medium sichern …
mobile-media-unsupported = Dieses Medium konnte nicht abgespielt werden
mobile-media-unsupported-detail = Dieses Format wird auf diesem Gerät nicht unterstützt.
mobile-media-flash = Dieses Medium verwendet Flash, das nicht unterstützt wird
mobile-media-external-title = Externes Medium öffnen?
mobile-media-external-body = Dieses Dokument verweist auf ein Medium bei { $host }.
mobile-media-external-open = Im Browser öffnen
mobile-media-external-file = Dieses Medium ist außerhalb des Dokuments gespeichert

scope-media = Video und Ton
media-play = Abspielen
media-pause = Pausieren
media-play-again = Erneut abspielen
media-play-named = { $title } abspielen
media-video = Video
media-sound = Ton
media-video-named = Video: { $title }
media-sound-named = Ton: { $title }
media-mute = Ton aus
media-unmute = Ton ein
media-position = Wiedergabeposition
media-time = { $time } / { $length }
media-time-said = { $time } von { $length }
media-enter-full-screen = Vollbild aktivieren
media-leave-full-screen = Vollbild beenden
media-open-floating = In schwebendem Fenster öffnen
media-put-back = Zurück auf die Seite
media-close-player = Player schließen
media-cant-play = Dieses Video konnte nicht abgespielt werden
media-cant-play-sound = Dieser Ton konnte nicht abgespielt werden
media-cant-play-about = Dieses System hat keinen Player für diese Art von Datei.
media-unsupported = Diese Art von Medien wird nicht unterstützt
media-flash = Dieses Video verwendet Flash, das nicht unterstützt wird
media-flash-about = Flash wird seit 2020 nicht mehr abgespielt. Fragen Sie nach einer Version dieser Datei ohne Flash.
media-file-outside = Dieses Medium ist außerhalb des Dokuments gespeichert
media-file-outside-about = Das Dokument nennt nur seine Datei, und diese App öffnet keine Dateien, die ein Dokument nennt.
media-refused = Dieses Medium verweist auf ein Ziel, das diese App nicht öffnet
media-save = Medium sichern …
media-save-failed = Das Medium konnte nicht gesichert werden
media-file-name = medium
media-ask-title = Externes Medium öffnen?
media-ask-body = Dieses Dokument verweist auf ein Medium bei { $host }.
media-ask-unencrypted = Der Link ist nicht verschlüsselt: Andere im Netzwerk könnten sehen oder ändern, was er öffnet.
media-open-in-browser = Im Browser öffnen
media-play-or-pause = Abspielen oder pausieren
media-seek-back = 5 Sekunden zurück
media-seek-forward = 5 Sekunden vor
media-mute-or-unmute = Ton aus- oder einschalten
media-play-full-screen = Im Vollbild abspielen

mobile-media-share = Save media…
mobile-media-unsupported = Couldn’t play this media
mobile-media-unsupported-detail = This format isn’t supported on this device.
mobile-media-flash = This media uses Flash, which isn’t supported
mobile-media-external-title = Open remote media?
mobile-media-external-body = This document links to media at { $host }.
mobile-media-external-open = Open in browser
mobile-media-external-file = This media is stored outside the document
mobile-scene3d-badge = 3D
mobile-scene3d-open = 3D-Modell öffnen
mobile-scene3d-model = 3D-Modell
mobile-scene3d-loading = 3D-Modell wird vorbereitet …
mobile-scene3d-error = 3D-Modell konnte nicht geöffnet werden
mobile-scene3d-reset = Ansicht zurücksetzen
mobile-scene3d-views = Ansichten
mobile-scene3d-default-view = Standardansicht
mobile-scene3d-render-mode = Darstellungsmodus
mobile-scene3d-lighting = Beleuchtung
mobile-scene3d-parts = Teile
mobile-scene3d-hide-part = { $name } ausblenden
mobile-scene3d-show-part = { $name } einblenden
mobile-scene3d-show-all = Alle einblenden
mobile-scene3d-section = Querschnitt
mobile-scene3d-expand = Maximieren
mobile-scene3d-restore = Auf der Seite zeigen
mobile-scene3d-solid = Volumenkörper
mobile-scene3d-solid-wireframe = Volumenkörper mit Drahtgitter
mobile-scene3d-solid-outline = Volumenkörper mit Umriss
mobile-scene3d-transparent = Transparent
mobile-scene3d-transparent-wireframe = Transparentes Drahtgitter
mobile-scene3d-illustration = Illustration
mobile-scene3d-shaded-illustration = Schattierte Illustration
mobile-scene3d-wireframe = Drahtgitter
mobile-scene3d-shaded-wireframe = Schattiertes Drahtgitter
mobile-scene3d-hidden-wireframe = Verdecktes Drahtgitter
mobile-scene3d-vertices = Eckpunkte
mobile-scene3d-shaded-vertices = Schattierte Eckpunkte
mobile-scene3d-bounding-box = Begrenzungsrahmen
mobile-scene3d-transparent-bounding-box = Transparenter Begrenzungsrahmen
mobile-scene3d-transparent-bounding-box-outline = Umriss des transparenten Begrenzungsrahmens
mobile-scene3d-light-artwork = Aus der Datei
mobile-scene3d-light-cad = CAD
mobile-scene3d-light-white = Weiß
mobile-scene3d-light-day = Tag
mobile-scene3d-light-night = Nacht
mobile-scene3d-light-hard = Hart
mobile-scene3d-light-primary = Primärfarben
mobile-scene3d-light-blue = Blau
mobile-scene3d-light-red = Rot
mobile-scene3d-light-cube = Würfel
mobile-scene3d-light-headlamp = Stirnlampe
mobile-scene3d-light-none = Keine
mobile-scene3d-section-off = Aus
mobile-scene3d-axis-x = X
mobile-scene3d-axis-y = Y
mobile-scene3d-axis-z = Z
mobile-scene3d-section-position = Position
mobile-scene3d-view-n = Ansicht { $n }
mobile-scene3d-part-n = Teil { $n }
scope-scene3d = 3D-Modell
scene3d-badge = 3D
scene3d-open = 3D-Modell öffnen
scene3d-model = 3D-Modell
scene3d-loading = 3D-Modell wird vorbereitet …
scene3d-error = 3D-Modell konnte nicht geöffnet werden
scene3d-reset = Ansicht zurücksetzen
scene3d-views = Ansichten
scene3d-default-view = Standardansicht
scene3d-view-n = Ansicht { $n }
scene3d-render-mode = Darstellungsmodus
scene3d-solid = Volumenkörper
scene3d-solid-wireframe = Volumenkörper mit Drahtgitter
scene3d-transparent = Transparent
scene3d-illustration = Illustration
scene3d-shaded-illustration = Schattierte Illustration
scene3d-wireframe = Drahtgitter
scene3d-hidden-wireframe = Verdecktes Drahtgitter
scene3d-vertices = Eckpunkte
scene3d-bounding-box = Begrenzungsrahmen
scene3d-lighting = Beleuchtung
scene3d-light-cad = CAD
scene3d-light-white = Weiß
scene3d-light-day = Tag
scene3d-light-night = Nacht
scene3d-light-headlamp = Stirnlampe
scene3d-light-artwork = Aus der Datei
scene3d-light-primary = Primärfarben
scene3d-light-cube = Würfel
scene3d-light-none = Keine
scene3d-parts = Teile
scene3d-part-n = Teil { $n }
scene3d-hide-part = { $name } ausblenden
scene3d-show-part = { $name } einblenden
scene3d-isolate-part = Nur { $name } einblenden
scene3d-show-all = Alle einblenden
scene3d-section = Querschnitt
scene3d-section-off = Aus
scene3d-axis-x = X
scene3d-axis-y = Y
scene3d-axis-z = Z
scene3d-section-position = Position
scene3d-percent = { $n } %
scene3d-expand = Maximieren
scene3d-restore = Auf der Seite zeigen
scene3d-orbit-left = Modell nach links drehen
scene3d-orbit-right = Modell nach rechts drehen
scene3d-orbit-up = Modell nach oben drehen
scene3d-orbit-down = Modell nach unten drehen
scene3d-zoom-in = Näher an das Modell
scene3d-zoom-out = Weiter weg vom Modell
settings-3d-open = 3D-Modelle automatisch öffnen
settings-3d-open-about = Modelle, die laut Dokument mit ihrer Seite geöffnet werden sollen, öffnen sich kurz darauf von selbst. Ist die Option aus, warten sie auf einen Klick.
