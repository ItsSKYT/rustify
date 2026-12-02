//! Translations. The Polish text is the lookup key (Rustify was written in Polish first);
//! each row gives English, German and Spanish. Missing keys fall back to the key itself.
//! `{}` marks a value inserted by `trf`, in order.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Pl = 0,
    En = 1,
    De = 2,
    Es = 3,
}

impl Lang {
    pub const ALL: [Lang; 4] = [Lang::En, Lang::Pl, Lang::De, Lang::Es];

    pub fn code(self) -> &'static str {
        match self {
            Lang::Pl => "pl",
            Lang::En => "en",
            Lang::De => "de",
            Lang::Es => "es",
        }
    }

    pub fn native_name(self) -> &'static str {
        match self {
            Lang::Pl => "Polski",
            Lang::En => "English",
            Lang::De => "Deutsch",
            Lang::Es => "Español",
        }
    }

    pub fn from_code(code: &str) -> Option<Lang> {
        match code.get(..2)?.to_ascii_lowercase().as_str() {
            "pl" => Some(Lang::Pl),
            "en" => Some(Lang::En),
            "de" => Some(Lang::De),
            "es" => Some(Lang::Es),
            _ => None,
        }
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(Lang::En as u8);

pub fn set(lang: Lang) {
    CURRENT.store(lang as u8, Ordering::Relaxed);
}

pub fn current() -> Lang {
    match CURRENT.load(Ordering::Relaxed) {
        0 => Lang::Pl,
        2 => Lang::De,
        3 => Lang::Es,
        _ => Lang::En,
    }
}

/// Language of the Windows user interface (falls back to English).
pub fn detect() -> Lang {
    crate::platform::locale().and_then(|l| Lang::from_code(&l)).unwrap_or(Lang::En)
}

/// Translate a fixed text.
pub fn tr(key: &'static str) -> &'static str {
    let lang = current();
    if let Some(row) = table().get(key) {
        return match lang {
            Lang::Pl => row.0,
            Lang::En => row.1,
            Lang::De => row.2,
            Lang::Es => row.3,
        };
    }
    key
}

/// Translate a template and insert `args` into its `{}` slots, in order.
pub fn trf(key: &'static str, args: &[&dyn std::fmt::Display]) -> String {
    let template = tr(key);
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    let mut i = 0;
    while let Some(pos) = rest.find("{}") {
        out.push_str(&rest[..pos]);
        if let Some(a) = args.get(i) {
            out.push_str(&a.to_string());
        }
        i += 1;
        rest = &rest[pos + 2..];
    }
    out.push_str(rest);
    out
}

type Row = (&'static str, &'static str, &'static str, &'static str);

fn table() -> &'static HashMap<&'static str, Row> {
    static T: OnceLock<HashMap<&'static str, Row>> = OnceLock::new();
    T.get_or_init(|| {
        let mut m = HashMap::new();
        for (key, en, de, es) in ROWS {
            m.insert(*key, (*key, *en, *de, *es));
        }
        // Keys whose Polish text differs from the key.
        m.insert("@afternoon", ("Dzień dobry", "Good afternoon", "Guten Tag", "Buenas tardes"));
        m
    })
}

#[rustfmt::skip]
const ROWS: &[(&str, &str, &str, &str)] = &[
    // ---- DJ / smart shuffle / other devices
    ("DJ", "DJ", "DJ", "DJ"),
    ("Uruchom DJ", "Start DJ", "DJ starten", "Iniciar DJ"),
    ("Uruchamiam DJ…", "Starting DJ…", "DJ wird gestartet…", "Iniciando DJ…"),
    ("Wstrzymaj", "Pause", "Pausieren", "Pausar"),
    ("Wznów", "Resume", "Fortsetzen", "Reanudar"),
    ("Teraz gra", "Now playing", "Läuft gerade", "Sonando ahora"),
    ("Następne", "Up next", "Als Nächstes", "A continuación"),
    ("Twój osobisty DJ od Spotify: dobiera muzykę pod Ciebie i zapowiada ją głosem.",
     "Your personal DJ from Spotify: picks music for you and introduces it with a voice.",
     "Dein persönlicher DJ von Spotify: wählt Musik für dich aus und moderiert sie.",
     "Tu DJ personal de Spotify: elige música para ti y la presenta con su voz."),
    ("DJ gra przez odtwarzacz Spotify (Soloist) i sam wybiera kolejne utwory. Przyciski „następny” i „poprzedni” sterują wtedy DJ-em.",
     "The DJ plays through Spotify's player (Soloist) and picks the next songs itself. Next and previous then control the DJ.",
     "Der DJ läuft über Spotifys Player (Soloist) und wählt die nächsten Songs selbst. Weiter und Zurück steuern dann den DJ.",
     "El DJ suena a través del reproductor de Spotify (Soloist) y elige las siguientes canciones. Siguiente y anterior controlan entonces al DJ."),
    ("Słuchasz na innym urządzeniu", "Playing on another device", "Wird auf einem anderen Gerät abgespielt", "Sonando en otro dispositivo"),
    ("Słuchaj tutaj", "Listen here", "Hier hören", "Escuchar aquí"),
    ("Rekomendacja", "Recommended", "Empfehlung", "Recomendación"),
    ("Odtwarzanie losowe włączone", "Shuffle on", "Zufallswiedergabe an", "Aleatorio activado"),
    ("Inteligentne odtwarzanie losowe – dodaję rekomendacje", "Smart shuffle – adding recommendations", "Intelligente Zufallswiedergabe – Empfehlungen werden hinzugefügt", "Aleatorio inteligente – añadiendo recomendaciones"),
    ("Odtwarzanie losowe wyłączone", "Shuffle off", "Zufallswiedergabe aus", "Aleatorio desactivado"),
    ("Połącz z urządzeniem", "Connect to a device", "Mit einem Gerät verbinden", "Conectar a un dispositivo"),
    ("To urządzenie", "this device", "dieses Gerät", "este dispositivo"),
    ("Odtwarzanie", "Playing", "Wiedergabe", "Reproduciendo"),
    ("Brak innych urządzeń. Otwórz Spotify na telefonie lub komputerze zalogowanym na to samo konto.",
     "No other devices. Open Spotify on a phone or computer signed in to the same account.",
     "Keine anderen Geräte. Öffne Spotify auf einem Handy oder Computer mit demselben Konto.",
     "No hay otros dispositivos. Abre Spotify en un móvil u ordenador con la misma cuenta."),
    ("Przenoszę odtwarzanie na {}…", "Moving playback to {}…", "Wiedergabe wird auf {} übertragen…", "Pasando la reproducción a {}…"),
    ("Urządzenia: {}", "Devices: {}", "Geräte: {}", "Dispositivos: {}"),
    ("Sortuj: {}", "Sort: {}", "Sortieren: {}", "Ordenar: {}"),
    ("Własna kolejność", "Custom order", "Eigene Reihenfolge", "Orden personalizado"),
    ("Wyczyść", "Clear", "Leeren", "Borrar"),
    // ---- login
    ("Łączenie ze Spotify…", "Connecting to Spotify…", "Verbinde mit Spotify…", "Conectando con Spotify…"),
    ("Dokończ logowanie w przeglądarce, która się otworzyła…", "Finish logging in in the browser window that just opened…", "Schließe die Anmeldung im geöffneten Browser ab…", "Termina de iniciar sesión en el navegador que se abrió…"),
    ("Zaloguj się kontem Spotify (wymagane Premium)", "Log in with your Spotify account (Premium required)", "Melde dich mit deinem Spotify-Konto an (Premium erforderlich)", "Inicia sesión con tu cuenta de Spotify (se requiere Premium)"),
    ("Otwórz ponownie przeglądarkę", "Open the browser again", "Browser erneut öffnen", "Abrir el navegador de nuevo"),
    ("Zaloguj się przez Spotify", "Log in with Spotify", "Mit Spotify anmelden", "Iniciar sesión con Spotify"),
    // ---- navigation / library
    ("Strona główna", "Home", "Startseite", "Inicio"),
    ("Szukaj", "Search", "Suche", "Buscar"),
    ("Twoja biblioteka", "Your Library", "Deine Bibliothek", "Tu biblioteca"),
    ("Playlista", "Playlist", "Playlist", "Playlist"),
    ("Playlisty", "Playlists", "Playlists", "Playlists"),
    ("Wykonawca", "Artist", "Künstler", "Artista"),
    ("Wykonawcy", "Artists", "Künstler", "Artistas"),
    ("Album", "Album", "Album", "Álbum"),
    ("Albumy", "Albums", "Alben", "Álbumes"),
    ("Singiel", "Single", "Single", "Sencillo"),
    ("EP", "EP", "EP", "EP"),
    ("Kompilacja", "Compilation", "Compilation", "Recopilatorio"),
    ("Podcast", "Podcast", "Podcast", "Pódcast"),
    ("Podcasty", "Podcasts", "Podcasts", "Pódcasts"),
    ("Polubione utwory", "Liked Songs", "Lieblingssongs", "Tus me gusta"),
    ("Moja playlista nr {}", "My Playlist #{}", "Meine Playlist Nr. {}", "Mi playlist n.º {}"),
    ("Pokaż mniej", "Show less", "Weniger anzeigen", "Mostrar menos"),
    ("Pokaż wszystko", "Show all", "Alle anzeigen", "Mostrar todo"),
    ("Ładowanie…", "Loading…", "Lädt…", "Cargando…"),
    // ---- home
    ("Dzień dobry", "Good morning", "Guten Morgen", "Buenos días"),
    ("Dobry wieczór", "Good evening", "Guten Abend", "Buenas noches"),
    ("Ostatnio odtwarzane", "Recently played", "Zuletzt gehört", "Escuchado recientemente"),
    ("Ostatnio odtwarzane utwory", "Recently played tracks", "Zuletzt gehörte Songs", "Canciones escuchadas recientemente"),
    ("Twoje topowe utwory", "Your top tracks", "Deine Top-Songs", "Tus canciones top"),
    ("Twoje topowe utwory w tym miesiącu", "Your top tracks this month", "Deine Top-Songs diesen Monat", "Tus canciones más escuchadas este mes"),
    ("Obserwowani wykonawcy", "Artists you follow", "Künstler, denen du folgst", "Artistas que sigues"),
    ("Twoje playlisty", "Your playlists", "Deine Playlists", "Tus playlists"),
    ("Twoje albumy", "Your albums", "Deine Alben", "Tus álbumes"),
    // ---- search
    ("Czego chcesz posłuchać?", "What do you want to play?", "Was möchtest du hören?", "¿Qué quieres escuchar?"),
    ("Wpisz nazwę utworu, wykonawcy, albumu lub playlisty", "Type the name of a song, artist, album or playlist", "Gib einen Song, Künstler, ein Album oder eine Playlist ein", "Escribe el nombre de una canción, artista, álbum o playlist"),
    ("Ostatnie wyszukiwania", "Recent searches", "Letzte Suchen", "Búsquedas recientes"),
    ("Najlepszy wynik", "Top result", "Top-Ergebnis", "Resultado principal"),
    ("Utwory", "Songs", "Songs", "Canciones"),
    ("Wyniki: {}", "Results: {}", "Ergebnisse: {}", "Resultados: {}"),
    // ---- track list / playlist page
    ("Szukaj w playliście", "Search in playlist", "In Playlist suchen", "Buscar en la playlist"),
    ("  •  ładowanie… ({})", "  •  loading… ({})", "  •  lädt… ({})", "  •  cargando… ({})"),
    ("{} utworów", "{} songs", "{} Songs", "{} canciones"),
    ("{} • {} utworów", "{} • {} songs", "{} • {} Songs", "{} • {} canciones"),
    ("{} • {} • {} utworów", "{} • {} • {} songs", "{} • {} • {} Songs", "{} • {} • {} canciones"),
    ("Playlista • {}", "Playlist • {}", "Playlist • {}", "Playlist • {}"),
    ("Podcast • {}", "Podcast • {}", "Podcast • {}", "Pódcast • {}"),
    ("Zapisz w bibliotece", "Save to library", "In Bibliothek speichern", "Guardar en tu biblioteca"),
    ("Zapisano w bibliotece", "Saved to library", "In Bibliothek gespeichert", "Guardado en tu biblioteca"),
    ("Zapisz", "Save", "Speichern", "Guardar"),
    ("Anuluj", "Cancel", "Abbrechen", "Cancelar"),
    ("Zmień nazwę", "Rename", "Umbenennen", "Cambiar nombre"),
    ("Nowa nazwa playlisty", "New playlist name", "Neuer Playlist-Name", "Nuevo nombre de la playlist"),
    ("Kliknij ponownie, aby usunąć", "Click again to delete", "Zum Löschen erneut klicken", "Haz clic de nuevo para eliminar"),
    ("Usuń playlistę", "Delete playlist", "Playlist löschen", "Eliminar playlist"),
    ("Tytuł", "Title", "Titel", "Título"),
    ("Czas", "Time", "Dauer", "Duración"),
    // ---- artist
    ("{} obserwujących", "{} followers", "{} Follower", "{} seguidores"),
    ("Obserwuj", "Follow", "Folgen", "Seguir"),
    ("Obserwujesz wykonawcę", "You follow this artist", "Du folgst diesem Künstler", "Ahora sigues a este artista"),
    ("Popularne", "Popular", "Beliebt", "Populares"),
    ("Single i EP", "Singles and EPs", "Singles und EPs", "Sencillos y EP"),
    ("Fani lubią też", "Fans also like", "Fans mögen auch", "A los fans también les gusta"),
    ("O wykonawcy", "About", "Über", "Acerca de"),
    // ---- queue / now playing / lyrics
    ("Kolejka", "Queue", "Warteschlange", "Cola"),
    ("kolejki", "the queue", "der Warteschlange", "la cola"),
    ("Następne w kolejce", "Next in queue", "Als Nächstes in der Warteschlange", "Siguiente en la cola"),
    ("Następne z: {}", "Next from: {}", "Als Nächstes aus: {}", "Siguiente de: {}"),
    ("Kolejka jest pusta", "The queue is empty", "Die Warteschlange ist leer", "La cola está vacía"),
    ("Teraz odtwarzane", "Now playing", "Läuft gerade", "Reproduciendo ahora"),
    ("Nic teraz nie gra", "Nothing is playing", "Gerade läuft nichts", "No se está reproduciendo nada"),
    ("Brak tekstu", "No lyrics", "Kein Songtext", "Sin letra"),
    ("Spotify nie ma tekstu dla tego utworu.", "Spotify has no lyrics for this song.", "Spotify hat keinen Songtext für diesen Titel.", "Spotify no tiene la letra de esta canción."),
    ("Tekst: {}", "Lyrics: {}", "Songtext: {}", "Letra: {}"),
    ("Pokaż tekst", "Show lyrics", "Songtext anzeigen", "Mostrar letra"),
    ("Otwórz kolejkę", "Open queue", "Warteschlange öffnen", "Abrir cola"),
    ("Dodano do kolejki", "Added to queue", "Zur Warteschlange hinzugefügt", "Añadido a la cola"),
    // ---- friends
    ("Aktywność znajomych", "Friend activity", "Aktivitäten von Freunden", "Actividad de amigos"),
    ("Brak aktywności. Obserwuj znajomych w Spotify, aby zobaczyć, czego słuchają.", "No activity yet. Follow friends on Spotify to see what they listen to.", "Noch keine Aktivität. Folge Freunden auf Spotify, um zu sehen, was sie hören.", "Aún no hay actividad. Sigue a tus amigos en Spotify para ver qué escuchan."),
    ("teraz", "now", "jetzt", "ahora"),
    ("{} min", "{} min", "{} Min.", "{} min"),
    ("{} godz.", "{} h", "{} Std.", "{} h"),
    ("{} dni", "{} d", "{} T.", "{} d"),
    // ---- context menu
    ("Dodaj do kolejki", "Add to queue", "Zur Warteschlange hinzufügen", "Añadir a la cola"),
    ("Odtwórz teraz", "Play now", "Jetzt abspielen", "Reproducir ahora"),
    ("Dodaj do playlisty", "Add to playlist", "Zur Playlist hinzufügen", "Añadir a una playlist"),
    ("+ Nowa playlista", "+ New playlist", "+ Neue Playlist", "+ Nueva playlist"),
    ("Usuń z Polubionych utworów", "Remove from Liked Songs", "Aus Lieblingssongs entfernen", "Quitar de Tus me gusta"),
    ("Zapisz w Polubionych utworach", "Save to Liked Songs", "Zu Lieblingssongs hinzufügen", "Guardar en Tus me gusta"),
    ("Przejdź do wykonawcy", "Go to artist", "Zum Künstler", "Ir al artista"),
    ("Przejdź do albumu", "Go to album", "Zum Album", "Ir al álbum"),
    ("Przejdź do radia utworu", "Go to song radio", "Zum Song-Radio", "Ir a la radio de la canción"),
    ("Uruchamiam radio…", "Starting radio…", "Radio wird gestartet…", "Iniciando radio…"),
    ("Usuń z tej playlisty", "Remove from this playlist", "Aus dieser Playlist entfernen", "Quitar de esta playlist"),
    ("Kopiuj link do utworu", "Copy song link", "Song-Link kopieren", "Copiar enlace de la canción"),
    ("Skopiowano link", "Link copied", "Link kopiert", "Enlace copiado"),
    // ---- settings
    ("Wklej klucz API Soloist", "Paste your Soloist API key", "Soloist-API-Schlüssel einfügen", "Pega tu clave API de Soloist"),
    ("Zapisano. Odtwarzacz uruchomi się po zalogowaniu.", "Saved. The player will start after you log in.", "Gespeichert. Der Player startet nach der Anmeldung.", "Guardado. El reproductor se iniciará al iniciar sesión."),
    ("Zapisano. Odtwarzacz działa.", "Saved. The player is running.", "Gespeichert. Der Player läuft.", "Guardado. El reproductor está funcionando."),
    ("Zapisano. Odtwarzacz działa – sparuj go z kontem (kroki poniżej).", "Saved. The player is running – pair it with your account (steps below).", "Gespeichert. Der Player läuft – koppele ihn mit deinem Konto (Schritte unten).", "Guardado. El reproductor está funcionando: vincúlalo con tu cuenta (pasos abajo)."),
    ("Nie znaleziono Soloist – wskaż plik programu", "Soloist was not found – choose the program file", "Soloist wurde nicht gefunden – wähle die Programmdatei", "No se encontró Soloist: elige el archivo del programa"),
    ("Ten plik nie istnieje – sprawdź ścieżkę", "This file does not exist – check the path", "Diese Datei existiert nicht – prüfe den Pfad", "Este archivo no existe: revisa la ruta"),
    ("Klucz API nie może być pusty", "The API key cannot be empty", "Der API-Schlüssel darf nicht leer sein", "La clave API no puede estar vacía"),
    ("Gotowy", "Ready", "Bereit", "Listo"),
    ("Uruchamianie…", "Starting…", "Wird gestartet…", "Iniciando…"),
    ("Zatrzymany", "Stopped", "Angehalten", "Detenido"),
    ("Nie sparowany", "Not paired", "Nicht gekoppelt", "Sin vincular"),
    ("Brak pliku", "File missing", "Datei fehlt", "Falta el archivo"),
    ("Brak klucza", "Key missing", "Schlüssel fehlt", "Falta la clave"),
    ("Błąd", "Error", "Fehler", "Error"),
    ("Stan odtwarzacza:", "Player status:", "Player-Status:", "Estado del reproductor:"),
    ("Wybierz plik…", "Choose file…", "Datei wählen…", "Elegir archivo…"),
    ("Wybierz", "Choose", "Auswählen", "Elegir"),
    ("Wykryj automatycznie", "Detect automatically", "Automatisch erkennen", "Detectar automáticamente"),
    ("Klucz API Soloist", "Soloist API key", "Soloist-API-Schlüssel", "Clave API de Soloist"),
    ("Klucz zapisany ✓", "Key saved ✓", "Schlüssel gespeichert ✓", "Clave guardada ✓"),
    ("Zmień", "Change", "Ändern", "Cambiar"),
    ("Pokaż", "Show", "Anzeigen", "Mostrar"),
    ("Ukryj", "Hide", "Verbergen", "Ocultar"),
    ("Wklej", "Paste", "Einfügen", "Pegar"),
    ("Zapisz i uruchom ponownie odtwarzacz", "Save and restart the player", "Speichern und Player neu starten", "Guardar y reiniciar el reproductor"),
    ("Otwórz stronę Soloist", "Open the Soloist page", "Soloist-Seite öffnen", "Abrir la página de Soloist"),
    ("Uruchamianie odtwarzacza…", "Starting the player…", "Player wird gestartet…", "Iniciando el reproductor…"),
    ("Pobierz Soloist dla swojego systemu i wygeneruj klucz API (przycisk „Otwórz stronę Soloist”).", "Download Soloist for your system and generate an API key (the “Open the Soloist page” button).", "Lade Soloist für dein System herunter und erzeuge einen API-Schlüssel (Schaltfläche „Soloist-Seite öffnen“).", "Descarga Soloist para tu sistema y genera una clave API (botón «Abrir la página de Soloist»)."),
    ("Wskaż plik programu, wklej klucz i kliknij „Zapisz i uruchom ponownie odtwarzacz”.", "Choose the program file, paste the key and click “Save and restart the player”.", "Wähle die Programmdatei, füge den Schlüssel ein und klicke auf „Speichern und Player neu starten“.", "Elige el archivo del programa, pega la clave y pulsa «Guardar y reiniciar el reproductor»."),
    ("Otwórz Spotify na telefonie lub komputerze w tej samej sieci.", "Open Spotify on a phone or computer on the same network.", "Öffne Spotify auf einem Handy oder Computer im selben Netzwerk.", "Abre Spotify en un teléfono u ordenador de la misma red."),
    ("Kliknij ikonę urządzeń i wybierz „Rustify”. Stan zmieni się na „Gotowy”.", "Click the devices icon and pick “Rustify”. The status changes to “Ready”.", "Tippe auf das Geräte-Symbol und wähle „Rustify“. Der Status wechselt zu „Bereit“.", "Pulsa el icono de dispositivos y elige «Rustify». El estado cambiará a «Listo»."),
    ("Parowanie robisz tylko raz – sesja zostanie zapamiętana.", "You only pair once – the session is remembered.", "Die Kopplung ist nur einmal nötig – die Sitzung wird gespeichert.", "Solo hay que vincularlo una vez: la sesión se recuerda."),
    ("Jak sparować Rustify ze Spotify", "How to pair Rustify with Spotify", "So koppelst du Rustify mit Spotify", "Cómo vincular Rustify con Spotify"),
    ("Konto", "Account", "Konto", "Cuenta"),
    ("Zalogowano jako", "Logged in as", "Angemeldet als", "Sesión iniciada como"),
    ("Wyloguj", "Log out", "Abmelden", "Cerrar sesión"),
    ("Odtwarzanie (Soloist)", "Playback (Soloist)", "Wiedergabe (Soloist)", "Reproducción (Soloist)"),
    ("Soloist to oficjalny odtwarzacz Spotify bez interfejsu. Rustify uruchamia go w tle i nim steruje.", "Soloist is Spotify's official player without a user interface. Rustify runs it in the background and controls it.", "Soloist ist der offizielle Spotify-Player ohne Oberfläche. Rustify startet ihn im Hintergrund und steuert ihn.", "Soloist es el reproductor oficial de Spotify sin interfaz. Rustify lo ejecuta en segundo plano y lo controla."),
    ("Pamięć podręczna", "Cache", "Cache", "Caché"),
    ("Ile miejsca na dysku Soloist może zająć na zapisane utwory. Zmiana działa po ponownym uruchomieniu odtwarzacza.", "How much disk space Soloist may use for cached songs. The change applies when the player restarts.", "Wie viel Speicherplatz Soloist für zwischengespeicherte Titel nutzen darf. Die Änderung gilt nach einem Neustart des Players.", "Cuánto espacio en disco puede usar Soloist para canciones en caché. El cambio se aplica al reiniciar el reproductor."),
    ("Informacje", "About", "Über", "Información"),
    ("Wersja", "Version", "Version", "Versión"),
    ("Licencja", "License", "Lizenz", "Licencia"),
    ("Folder danych", "Data folder", "Datenordner", "Carpeta de datos"),
    ("Otwórz folder", "Open folder", "Ordner öffnen", "Abrir carpeta"),
    ("Ustawienia", "Settings", "Einstellungen", "Ajustes"),
    ("Język", "Language", "Sprache", "Idioma"),
    ("Silnik odtwarzania", "Playback engine", "Wiedergabe-Engine", "Motor de reproducción"),
    ("Aktywny: {}", "Active: {}", "Aktiv: {}", "Activo: {}"),
    ("Soloist to oficjalny odtwarzacz Spotify bez interfejsu. Rustify uruchamia go w tle i nim steruje. Pobierz Soloist dla swojego systemu i wygeneruj klucz na developer.spotify.com/documentation/soloist.",
     "Soloist is Spotify's official player without a user interface. Rustify runs it in the background and controls it. Download Soloist for your system and generate a key at developer.spotify.com/documentation/soloist.",
     "Soloist ist Spotifys offizieller Player ohne Benutzeroberfläche. Rustify startet ihn im Hintergrund und steuert ihn. Lade Soloist für dein System herunter und erstelle einen Schlüssel auf developer.spotify.com/documentation/soloist.",
     "Soloist es el reproductor oficial de Spotify sin interfaz. Rustify lo ejecuta en segundo plano y lo controla. Descarga Soloist para tu sistema y genera una clave en developer.spotify.com/documentation/soloist."),
    ("Puste = wykryj automatycznie", "Empty = detect automatically", "Leer = automatisch erkennen", "Vacío = detectar automáticamente"),
    ("Ścieżka do programu Soloist", "Path to the Soloist program", "Pfad zum Soloist-Programm", "Ruta del programa Soloist"),
    ("Klucz API Soloist (zostaw puste, aby nie zmieniać)", "Soloist API key (leave empty to keep the current one)", "Soloist-API-Schlüssel (leer lassen, um ihn zu behalten)", "Clave API de Soloist (déjala vacía para no cambiarla)"),
    ("Klucz API: zapisany ✓ (wpisz nowy tylko, jeśli chcesz go zmienić)", "API key: saved ✓ (enter a new one only to change it)", "API-Schlüssel: gespeichert ✓ (nur zum Ändern einen neuen eingeben)", "Clave API: guardada ✓ (escribe una nueva solo para cambiarla)"),
    ("Klucz API: brak", "API key: missing", "API-Schlüssel: fehlt", "Clave API: no configurada"),
    ("Zapisz i uruchom", "Save & start", "Speichern & starten", "Guardar e iniciar"),
    ("Uruchamiam Soloist…", "Starting Soloist…", "Soloist wird gestartet…", "Iniciando Soloist…"),
    ("Pierwsze uruchomienie: otwórz Spotify na telefonie lub innym urządzeniu w tej samej sieci, kliknij ikonę urządzeń i wybierz „Rustify”. Sesja zostanie zapamiętana.",
     "First run: open Spotify on your phone or another device on the same network, tap the devices icon and choose “Rustify”. The session is remembered.",
     "Erster Start: Öffne Spotify auf dem Handy oder einem anderen Gerät im selben Netzwerk, tippe auf das Geräte-Symbol und wähle „Rustify“. Die Sitzung wird gespeichert.",
     "Primera vez: abre Spotify en tu móvil u otro dispositivo de la misma red, toca el icono de dispositivos y elige «Rustify». La sesión se recordará."),
    // ---- engine / backend messages
    ("Odtwarzacz nie jest uruchomiony", "The player is not running", "Der Player läuft nicht", "El reproductor no está en marcha"),
    ("Łączenie z Soloist…", "Connecting to Soloist…", "Verbinde mit Soloist…", "Conectando con Soloist…"),
    ("Spotify Soloist – gotowy", "Spotify Soloist – ready", "Spotify Soloist – bereit", "Spotify Soloist – listo"),
    ("Sparuj jednorazowo: otwórz Spotify (telefon lub PC w tej samej sieci), kliknij ikonę urządzeń i wybierz „Rustify”",
     "Pair once: open Spotify (phone or PC on the same network), tap the devices icon and choose “Rustify”",
     "Einmalig koppeln: Öffne Spotify (Handy oder PC im selben Netzwerk), tippe auf das Geräte-Symbol und wähle „Rustify“",
     "Vincula una vez: abre Spotify (móvil o PC en la misma red), toca el icono de dispositivos y elige «Rustify»"),
    ("Najpierw sparuj Soloist: w aplikacji Spotify wybierz urządzenie „Rustify”", "Pair Soloist first: choose the “Rustify” device in the Spotify app", "Koppel zuerst Soloist: Wähle in der Spotify-App das Gerät „Rustify“", "Primero vincula Soloist: elige el dispositivo «Rustify» en la app de Spotify"),
    ("Odtwarzacz nie jest gotowy – sprawdź Ustawienia", "The player is not ready – check Settings", "Der Player ist nicht bereit – prüfe die Einstellungen", "El reproductor no está listo – revisa los Ajustes"),
    ("Odtwarzacz się zamknął – uruchamiam ponownie…", "The player closed – restarting…", "Der Player wurde beendet – starte neu…", "El reproductor se cerró – reiniciando…"),
    ("{} – sprawdź Ustawienia", "{} – check Settings", "{} – prüfe die Einstellungen", "{} – revisa los Ajustes"),
    ("Brak soloist.exe i klucza API – uzupełnij je w Ustawieniach", "soloist.exe and the API key are missing – add them in Settings", "soloist.exe und der API-Schlüssel fehlen – trage sie in den Einstellungen ein", "Faltan soloist.exe y la clave API – añádelos en Ajustes"),
    ("Brak klucza API Soloist – wpisz go w Ustawieniach", "The Soloist API key is missing – enter it in Settings", "Der Soloist-API-Schlüssel fehlt – trage ihn in den Einstellungen ein", "Falta la clave API de Soloist – escríbela en Ajustes"),
    ("Nie znaleziono soloist.exe ({}) – wskaż ścieżkę w Ustawieniach", "soloist.exe not found ({}) – set the path in Settings", "soloist.exe nicht gefunden ({}) – gib den Pfad in den Einstellungen an", "No se encontró soloist.exe ({}) – indica la ruta en Ajustes"),
    ("Soloist nie wystartował: {}", "Soloist did not start: {}", "Soloist ist nicht gestartet: {}", "Soloist no se inició: {}"),
    ("Soloist: {}", "Soloist: {}", "Soloist: {}", "Soloist: {}"),
    ("błąd", "error", "Fehler", "error"),
    ("Brak połączenia ze Spotify – ponawiam…", "No connection to Spotify – retrying…", "Keine Verbindung zu Spotify – neuer Versuch…", "Sin conexión con Spotify – reintentando…"),
    ("Sesja wygasła: {}", "Session expired: {}", "Sitzung abgelaufen: {}", "La sesión ha caducado: {}"),
    ("zaloguj się ponownie", "log in again", "bitte erneut anmelden", "vuelve a iniciar sesión"),
    ("Logowanie nieudane: {}", "Login failed: {}", "Anmeldung fehlgeschlagen: {}", "Error al iniciar sesión: {}"),
    ("Wyszukiwanie: {}", "Search: {}", "Suche: {}", "Búsqueda: {}"),
    ("Polubione: {}", "Liked Songs: {}", "Lieblingssongs: {}", "Tus me gusta: {}"),
    ("Biblioteka: {}", "Library: {}", "Bibliothek: {}", "Biblioteca: {}"),
    ("Zmiana nazwy: {}", "Rename: {}", "Umbenennen: {}", "Cambiar nombre: {}"),
    ("Usuwanie playlisty: {}", "Deleting playlist: {}", "Playlist löschen: {}", "Eliminar playlist: {}"),
    ("Usuwanie z playlisty: {}", "Removing from playlist: {}", "Aus Playlist entfernen: {}", "Quitar de la playlist: {}"),
    ("Przenoszenie utworu: {}", "Moving song: {}", "Song verschieben: {}", "Mover canción: {}"),
    ("Usunięto playlistę z biblioteki", "Playlist removed from your library", "Playlist aus deiner Bibliothek entfernt", "Playlist eliminada de tu biblioteca"),
    ("Usunięto „{}” z playlisty", "Removed “{}” from the playlist", "„{}“ aus der Playlist entfernt", "Se quitó «{}» de la playlist"),
    ("Dodano „{}” do playlisty", "Added “{}” to the playlist", "„{}“ zur Playlist hinzugefügt", "Se añadió «{}» a la playlist"),
    ("Utworzono playlistę „{}”", "Created playlist “{}”", "Playlist „{}“ erstellt", "Playlist «{}» creada"),
    ("Nie udało się utworzyć playlisty: {}", "Could not create the playlist: {}", "Playlist konnte nicht erstellt werden: {}", "No se pudo crear la playlist: {}"),
    ("Nie udało się dodać do playlisty: {}", "Could not add to the playlist: {}", "Konnte nicht zur Playlist hinzufügen: {}", "No se pudo añadir a la playlist: {}"),
    ("nie można odtworzyć", "cannot be played", "kann nicht abgespielt werden", "no se puede reproducir"),
    ("pusta playlista", "empty playlist", "leere Playlist", "playlist vacía"),
    ("brak polubionych", "no liked songs", "keine Lieblingssongs", "no hay canciones que te gusten"),
    ("Brak utworów do odtworzenia", "Nothing to play", "Nichts zum Abspielen", "No hay nada que reproducir"),
    ("Radio: {}", "Radio: {}", "Radio: {}", "Radio: {}"),
    ("brak radia dla utworu", "no radio for this song", "kein Radio für diesen Song", "no hay radio para esta canción"),
    ("nieznany format radia", "unknown radio format", "unbekanntes Radioformat", "formato de radio desconocido"),
    ("utworu nie ma na tej playliście", "the song is not on this playlist", "der Song ist nicht in dieser Playlist", "la canción no está en esta playlist"),
    ("playlisty nie ma w bibliotece", "the playlist is not in your library", "die Playlist ist nicht in deiner Bibliothek", "la playlist no está en tu biblioteca"),
    ("nieoczekiwana odpowiedź przy tworzeniu playlisty", "unexpected reply while creating the playlist", "unerwartete Antwort beim Erstellen der Playlist", "respuesta inesperada al crear la playlist"),
    ("Spotify nie zwrócił danych dla {}", "Spotify returned no data for {}", "Spotify hat keine Daten für {} geliefert", "Spotify no devolvió datos para {}"),
    // ---- soloist process
    ("Nie można uruchomić {}: {}", "Cannot start {}: {}", "{} kann nicht gestartet werden: {}", "No se puede iniciar {}: {}"),
    ("kompilacja Soloist wygasła (90 dni) – pobierz nową wersję", "the Soloist build has expired (90 days) – download a new one", "der Soloist-Build ist abgelaufen (90 Tage) – lade eine neue Version herunter", "la versión de Soloist ha caducado (90 días) – descarga una nueva"),
    ("Soloist zakończył się ({}): {}", "Soloist exited ({}): {}", "Soloist wurde beendet ({}): {}", "Soloist terminó ({}): {}"),
    ("Soloist nie otworzył WebSocket API w ciągu 15 s", "Soloist did not open its WebSocket API within 15 s", "Soloist hat seine WebSocket-API nicht innerhalb von 15 s geöffnet", "Soloist no abrió su API WebSocket en 15 s"),
    ("Połączenie z Soloist zostało zamknięte", "The connection to Soloist was closed", "Die Verbindung zu Soloist wurde geschlossen", "Se cerró la conexión con Soloist"),
    ("Soloist połączony", "Soloist connected", "Soloist verbunden", "Soloist conectado"),
    // ---- core / web api
    ("port 8898 zajęty – zamknij inne programy logujące do Spotify", "port 8898 is busy – close other apps that log in to Spotify", "Port 8898 ist belegt – schließe andere Apps, die sich bei Spotify anmelden", "el puerto 8898 está ocupado – cierra otras apps que inicien sesión en Spotify"),
    ("Przekroczono czas logowania (5 min)", "Login timed out (5 min)", "Zeitüberschreitung bei der Anmeldung (5 Min.)", "Se agotó el tiempo para iniciar sesión (5 min)"),
    ("Spotify nie zwrócił refresh tokenu", "Spotify did not return a refresh token", "Spotify hat kein Refresh-Token geliefert", "Spotify no devolvió un token de actualización"),
    ("Spotify jest przeciążony – spróbuj za chwilę ({})", "Spotify is busy – try again in a moment ({})", "Spotify ist überlastet – versuche es gleich noch einmal ({})", "Spotify está saturado – inténtalo en un momento ({})"),
    ("nie udało się odczytać nazwy użytkownika (HTTP {})", "could not read the username (HTTP {})", "Benutzername konnte nicht gelesen werden (HTTP {})", "no se pudo leer el nombre de usuario (HTTP {})"),
    ("Spotify jest przeciążony – nie udało się odczytać nazwy użytkownika, spróbuj ponownie", "Spotify is busy – could not read the username, please try again", "Spotify ist überlastet – Benutzername konnte nicht gelesen werden, bitte erneut versuchen", "Spotify está saturado – no se pudo leer el nombre de usuario, inténtalo de nuevo"),
    ("odświeżenie tokenu nieudane (HTTP {}) – zaloguj się ponownie", "token refresh failed (HTTP {}) – log in again", "Token-Aktualisierung fehlgeschlagen (HTTP {}) – bitte erneut anmelden", "no se pudo renovar el token (HTTP {}) – vuelve a iniciar sesión"),
    ("Spotify odrzucił logowanie: {}", "Spotify rejected the login: {}", "Spotify hat die Anmeldung abgelehnt: {}", "Spotify rechazó el inicio de sesión: {}"),
    ("nieprawidłowy parametr state w przekierowaniu", "invalid state parameter in the redirect", "ungültiger state-Parameter in der Weiterleitung", "parámetro state no válido en la redirección"),
    ("Spotify ogranicza zapytania (429), spróbuj za {} s", "Spotify is rate limiting (429), try again in {} s", "Spotify begrenzt Anfragen (429), versuche es in {} s erneut", "Spotify está limitando las peticiones (429), inténtalo en {} s"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_match_in_every_language() {
        for (key, en, de, es) in ROWS {
            let n = key.matches("{}").count();
            for t in [en, de, es] {
                assert_eq!(t.matches("{}").count(), n, "placeholder mismatch for {key:?}");
            }
        }
    }

    #[test]
    fn trf_inserts_values() {
        set(Lang::En);
        assert_eq!(trf("{} utworów", &[&12]), "12 songs");
        set(Lang::Pl);
        assert_eq!(trf("{} utworów", &[&12]), "12 utworów");
    }
}
