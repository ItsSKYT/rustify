<div align="center">

<img src="assets/rustify.png" width="140" alt="Logo Rustify" />

# Rustify

**Lekki desktopowy klient Spotify napisany w Rust + [GPUI](https://www.gpui.rs/).**
Ta sama muzyka, ta sama biblioteka, ułamek pamięci.

![Rust](https://img.shields.io/badge/Rust-2024-orange?logo=rust)
![GPUI](https://img.shields.io/badge/UI-GPUI-blue)
![Systemy](https://img.shields.io/badge/systemy-Windows%20%7C%20Linux%20%7C%20macOS-lightgrey)
![CI](https://img.shields.io/badge/CI-GitHub%20Actions-2088FF?logo=githubactions&logoColor=white)
![Status](https://img.shields.io/badge/status-wczesna%20wersja-yellow)
![Licencja](https://img.shields.io/badge/licencja-GPL--3.0-green)

[English](README.md) · **Polski**

<img src="docs/screenshot.png" alt="Zrzut ekranu Rustify" width="900" />

<sub>Poglądowa makieta z przykładową zawartością.</sub>

</div>

---

## Po co?

Oficjalna aplikacja Spotify na komputer to w praktyce cała przeglądarka Chromium i potrafi
zajmować **ok. 400 MB RAM-u** tylko po to, żeby grać muzykę w tle.

Rustify to natywna aplikacja: interfejs rysowany przez GPU (GPUI, framework, na którym działa
edytor Zed) na małym, ręcznie napisanym rdzeniu w Rust, który rozmawia ze Spotify zwykłym HTTPS.
Muzykę odtwarza **Spotify Soloist**, oficjalny odtwarzacz Spotify bez interfejsu.

| | Oficjalna aplikacja | Rustify |
|---|---|---|
| Proces interfejsu | ~400 MB | **~115 MB** |
| Odtwarzacz audio | wbudowany | Spotify Soloist, **~60 MB** |
| Plik aplikacji | — | **~10 MB** (+ Soloist) |

<sub>Pomiar na jednym komputerze z Windows 11, biblioteka ok. 170 playlist, załadowana strona główna. U Ciebie wartości będą inne.</sub>

## Funkcje

**Słuchanie**
- 🎵 Odtwarzanie przez Spotify Soloist (oficjalny, jakość Premium)
- ⏯️ Play / pauza / przewijanie / następny / poprzedni, głośność z wyciszaniem
- 🔀 Losowo, 🔁 powtarzanie (wszystko / jeden), kolejka z „dodaj do kolejki” i przeskakiwaniem
- 🎧 **AI DJ**: DJ Spotify z zapowiedziami głosowymi, odtwarzany przez oficjalny odtwarzacz Spotify
- 🔀 **Inteligentne odtwarzanie losowe**: wplata w kolejkę rekomendacje pasujące do playlisty (oznaczone ✨)
- 📻 Radio utworu i **autoodtwarzanie**: gdy kolejka się skończy, gra podobna muzyka
- 📱 **Urządzenia Spotify Connect**: lista Twoich urządzeń i przenoszenie odtwarzania między nimi
- ⏯️ **Kontynuacja słuchania**: po uruchomieniu czeka ostatni utwór (także z telefonu), zatrzymany
  w miejscu przerwania; „Słuchaj tutaj” przejmuje to, co gra na innym urządzeniu
- ⌨️ Globalne **klawisze multimedialne** (Windows) / **MPRIS** z informacją o utworze (Linux) i skróty klawiszowe
- 🎤 Zsynchronizowane **teksty piosenek** z podświetloną linijką (kliknięcie linijki przewija utwór)
- 🎙️ Podcasty: strony podcastów i odcinki

**Twoja biblioteka**
- ❤️ Polubione utwory, playlisty, zapisane albumy, obserwowani wykonawcy, zapisane podcasty
- ✅ Wypełnione serduszka przy polubionych i ptaszek przy utworach, które już są na Twoich playlistach
- ✏️ Edycja playlist: tworzenie, zmiana nazwy, usuwanie, dodawanie i usuwanie utworów, **przeciąganie, by zmienić kolejność**
- 🔎 Filtrowanie i sortowanie playlisty, ostatnie wyszukiwania
- 👥 Panel aktywności znajomych
- 🪟 Zapamiętuje rozmiar i pozycję okna

**Przeglądanie**
- 🏠 Strona główna z ostatnio odtwarzanymi, Twoimi albumami, wykonawcami i playlistami
- 🔍 Wyszukiwanie utworów, albumów i wykonawców (+ playlisty i podcasty, gdy są dostępne)
- 🎤 Strony wykonawców: popularne utwory, albumy, single, „Fani lubią też” i biografia
- 💿 Strony albumów, kolor nagłówka dobierany do okładki
- ✨ Płynne animacje stron, paneli, menu i komunikatów (tylko w trakcie animacji, bez obciążania procesora w spoczynku)
- 🌍 Interfejs po **angielsku, polsku, niemiecku i hiszpańsku** (według języka Windows, zmiana w Ustawieniach)

## Jak to działa

```
┌──────────────────────────── Rustify.exe ────────────────────────────┐
│  Interfejs GPUI (ui.rs)                                               │
│        │  komendy / zdarzenia (kanały)                                │
│  Wątek backendu (tokio)                                               │
│   ├─ core.rs       logowanie OAuth 2.0 + PKCE, odświeżanie tokenu,    │
│   │                klient HTTPS wewnętrznego API Spotify              │
│   │                (max 6 równoległych zapytań, ponawianie)           │
│   ├─ internal.rs   biblioteka, playlisty, albumy, wykonawcy,          │
│   │                podcasty, wyszukiwanie, radio, teksty, edycja      │
│   ├─ collection.rs polubione / zapisane albumy / obserwowani          │
│   └─ soloist.rs    uruchamia soloist.exe i steruje nim przez          │
│                    lokalny WebSocket (tylko 127.0.0.1)                │
└───────────────────────────────────────────────────────────────────────┘
                         │                         │
              wewnętrzne API Spotify        soloist.exe (oficjalny)
                     (HTTPS)                 odtwarza dźwięk
```

- **Bez librespot w działaniu.** Rustify ma własny mały rdzeń. Z librespot wzięte są tylko
  schematy protobuf (licencja MIT, kompilowane przy budowaniu).
- **Bez stałego połączenia** z serwerami Spotify. Wszystko to zwykłe HTTPS, więc rdzeń
  w spoczynku praktycznie nie używa procesora.
- **Rustify nie dekoduje ani nie odszyfrowuje dźwięku.** Odtwarzaniem zajmuje się Soloist.

## Wymagania

| | Obsługiwane |
|---|---|
| Windows | 10 / 11, x64 |
| Linux | x64 i ARM64 (X11 lub Wayland, sterownik GPU z Vulkanem) |
| macOS | 13+ na Apple Silicon (Soloist działa tylko na Apple Silicon) |

- Konto **Spotify Premium** (wymagane przez Soloist)
- Paczka **Spotify Soloist** i Twój osobisty **klucz API Soloist**, oba z
  [developer.spotify.com/documentation/soloist](https://developer.spotify.com/documentation/soloist)
  (bezpłatne z kontem Premium; wersje wygasają po 90 dniach)

## Pierwsze kroki

### 1. Instalacja

**Pobierz** paczkę dla swojego systemu ze strony [Releases](../../releases):

| System | Plik | Instalacja |
|---|---|---|
| Windows | `Rustify-windows-x64.zip` | Rozpakuj gdziekolwiek i uruchom `rustify.exe`. |
| Linux | `Rustify-linux-x64.tar.gz` / `-arm64` | Rozpakuj i uruchom `./install.sh` (instaluje do `~/.local` i dodaje skrót w menu) albo po prostu `./rustify`. |
| macOS | `Rustify-macos-arm64.zip` | Rozpakuj i przenieś **Rustify.app** do Aplikacji. Aplikacja nie jest notaryzowana: za pierwszym razem kliknij prawym → **Otwórz** (albo `xattr -dr com.apple.quarantine /Applications/Rustify.app`). |

**Albo zbuduj samodzielnie** aktualnym stabilnym Rustem:

```sh
git clone <to repozytorium>
cd Rustify
cargo build --release      # → target/release/rustify(.exe)
```

Na Linuksie potrzebne są też biblioteki do budowania GPUI, np. na Debianie/Ubuntu:

```sh
sudo apt install pkg-config libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev \
  libvulkan-dev libfontconfig-dev libfreetype-dev libx11-xcb-dev libxcb1-dev libzstd-dev
```

Każdy push jest budowany i testowany na wszystkich trzech systemach przez GitHub Actions,
a wypchnięcie tagu, np. `v0.1.0`, tworzy szkic wydania z gotowymi paczkami.

### 2. Soloist

1. Zaloguj się na [developer.spotify.com](https://developer.spotify.com/documentation/soloist/tutorials/getting-started)
   i wygeneruj **klucz API Soloist**.
2. Pobierz `soloist_release_windows_x86_64.zip`
   ([strona pobierania](https://developer.spotify.com/documentation/soloist/reference/downloads-and-updates)).
3. Rozpakuj do folderu Soloist dla Rustify (albo gdziekolwiek indziej i wskaż ścieżkę w Ustawieniach):

   | System | Gdzie umieścić `soloist` / `soloist.exe` |
   |---|---|
   | Windows | `%LOCALAPPDATA%\rustify\soloist\` |
   | Linux | `~/.cache/rustify/soloist/` |
   | macOS | `~/Library/Caches/rustify/soloist/` (potem `xattr -d com.apple.quarantine soloist`) |

> Paczki Soloist i klucze API są osobiste. Spotify nie pozwala ich rozpowszechniać,
> dlatego Rustify nigdy nie zawiera Soloist.

### 3. Pierwsze uruchomienie

1. Uruchom Rustify i kliknij **Zaloguj się przez Spotify**. Przeglądarka otworzy
   zwykłą stronę logowania Spotify, a Rustify odbierze wynik na `127.0.0.1:8898`.
2. Otwórz **Ustawienia** (⚙️). W sekcji **Odtwarzanie (Soloist)** wskaż program Soloist
   (**Wybierz plik…** albo **Wykryj automatycznie**), wklej klucz API (**Wklej**) i kliknij
   **Zapisz i uruchom ponownie odtwarzacz**. Gdy wszystko działa, plakietka stanu zmieni się na
   zieloną (**Gotowy**); jeśli nie, przyczyna pojawi się od razu pod spodem. W Ustawieniach
   zmienisz też rozmiar pamięci podręcznej (300 MB – 5 GB), język interfejsu, konto i otworzysz
   folder danych.
3. **Sparuj jednorazowo:** otwórz Spotify na telefonie lub komputerze w tej samej sieci,
   dotknij ikony urządzeń i wybierz **„Rustify”**. Soloist zapamięta sesję.

Gotowe. Kliknij dowolny utwór, a zacznie grać.

## Skróty klawiszowe

| Skrót | Działanie |
|---|---|
| `Spacja` | Play / pauza |
| `Ctrl` + `→` / `←` | Następny / poprzedni utwór |
| `Ctrl` + `↑` / `↓` | Głośniej / ciszej |
| `Ctrl` + `L` lub `Ctrl` + `K` | Przejdź do wyszukiwania |
| `Alt` + `←` | Wstecz |
| `Ctrl` + `Q` | Zamknij |
| Klawisze multimedialne | Play/pauza, następny, poprzedni, stop (w całym systemie na Windows, przez MPRIS na Linuksie) |

Prawy przycisk na utworze: dodaj do kolejki, odtwórz teraz, dodaj do playlisty, polub,
przejdź do wykonawcy / albumu, radio utworu, usuń z playlisty, kopiuj link.

## Gdzie są Twoje dane

Wszystko zostaje na Twoim komputerze: w `%LOCALAPPDATA%\rustify\` (Windows),
`~/.cache/rustify/` (Linux) albo `~/Library/Caches/rustify/` (macOS):

| Plik / folder | Zawartość |
|---|---|
| `settings.json` | Token odświeżania, nazwa użytkownika, głośność, język, ścieżka Soloist i **klucz API**. Traktuj jak hasło. |
| `rustify.log` | Log ostatniego uruchomienia (bez tokenów i tekstów piosenek) |
| `soloist\` | Twoja paczka Soloist |
| `soloist-data\`, `soloist-cache\` | Sparowana sesja Soloist i jego pamięć podręczna audio (domyślnie 300 MB, do 5 GB w Ustawieniach) |

Wylogowanie z Rustify usuwa zapisany token odświeżania.

## Znane ograniczenia

- **Brak pobierania offline.** Pobierane pliki Spotify są chronione DRM; Rustify tego nie
  obchodzi i nie będzie obchodzić.
- **Spotify Connect:** widzisz swoje urządzenia i przenosisz odtwarzanie, ale z Rustify nie
  zmienisz głośności innego urządzenia. Urządzenie wyjściowe audio, crossfade i jakość dźwięku
  nie są konfigurowalne (Soloist ich nie udostępnia).
- **Inteligentne odtwarzanie losowe** to rozwiązanie Rustify (Soloist nie pozwala włączyć wersji
  Spotify). Działa na listach, które prowadzi Rustify; gdy gra DJ albo inne urządzenie, losowanie
  działa jak zwykłe losowanie Spotify.
- **macOS:** na razie bez klawiszy multimedialnych i „Teraz odtwarzane” w systemie, tylko
  Maki z Apple Silicon (Soloist nie ma wersji na Intel). Aplikacja ma podpis ad-hoc, ale nie
  jest notaryzowana.
- **Linux:** potrzebny sterownik GPU z obsługą Vulkana (GPUI rysuje przez Vulkan).
- Podcasty i playlisty w wyszukiwaniu pochodzą z publicznego Web API Spotify, które często
  ogranicza zapytania od takich klientów. Gdy odmawia, te półki są po prostu ukryte.
- Przy pierwszym logowaniu nowego konta nazwa użytkownika jest jednorazowo pobierana z Web API
  i może to potrwać do minuty, jeśli jest przeciążone.
- Wersje Soloist wygasają po 90 dniach. Rustify poinformuje, kiedy pobrać nową.

## Rozwiązywanie problemów

| Problem | Rozwiązanie |
|---|---|
| Stan „Nie sparowany” / pasek „Sparuj jednorazowo…” nie znika | Wybierz **Rustify** na liście urządzeń Spotify na innym urządzeniu w **tej samej sieci**. Jeśli go tam nie ma, zezwól `soloist.exe` na dostęp w Zaporze Windows (sieci prywatne). |
| „Kompilacja Soloist wygasła” | Pobierz nową wersję Soloist (co 90 dni). |
| Nic nie gra, nie ma paska | Otwórz Ustawienia: tam widać, dlaczego odtwarzacz nie działa (brak klucza, nie znaleziono pliku…). |
| Port 8898 zajęty przy logowaniu | Zamknij inne programy logujące się do Spotify przez przeglądarkę i spróbuj ponownie. |
| macOS mówi, że aplikacja „jest uszkodzona” lub „nie można jej otworzyć” | Po prostu nie jest notaryzowana: prawy przycisk → Otwórz albo `xattr -dr com.apple.quarantine /Applications/Rustify.app`. |
| Linux: okno się nie otwiera | Zainstaluj sterownik Vulkana (np. `mesa-vulkan-drivers`). Jeśli program pada z błędem Wayland, uruchom go przez `RUSTIFY_X11=1 rustify`, żeby użył X11 (pod WSL dzieje się to automatycznie). |
| Coś innego | Zajrzyj do `rustify.log` w folderze danych podanym wyżej. |

Dla programistów: ustaw `set RUSTIFY_SELFTEST=1` przed uruchomieniem Rustify. Sprawdzi wtedy
każde wywołanie wewnętrznego API na Twoim koncie (tylko odczyt) i zapisze w logu same liczby.

## Struktura projektu

```
src/
  main.rs        start aplikacji, jedna instancja, okno
  ui.rs          cały interfejs GPUI
  i18n.rs        tłumaczenia (en, pl, de, es)
  input.rs       pole tekstowe
  backend.rs     kolejka, silnik odtwarzania, komendy i zdarzenia
  core.rs        własny rdzeń Spotify: OAuth/PKCE, tokeny, klient HTTPS
  internal.rs    wewnętrzne API Spotify (metadane, playlisty, wyszukiwanie, teksty…)
  collection.rs  polubione / zapisane albumy / obserwowani wykonawcy
  api.rs         mały klient publicznego Web API (tylko jako zapas)
  soloist.rs     proces Soloist + sterowanie przez WebSocket
  mediakeys.rs   klawisze multimedialne (Windows) / MPRIS (Linux)
  platform.rs    pomocnicze funkcje systemowe (język, nazwy plików)
  single.rs      jedna instancja + sprzątanie osieroconego Soloist
  icons.rs       wbudowane ikony SVG
proto/           schematy protobuf Spotify (z librespot, MIT)
assets/          ikona aplikacji
packaging/       plik .desktop i skrypt instalacyjny dla Linuksa, Info.plist dla macOS
.github/         workflowy CI i wydań
```

## Zastrzeżenia

Rustify to niezależny, nieoficjalny projekt. **Nie jest powiązany ze Spotify AB, nie jest przez
nie wspierany ani sponsorowany.** „Spotify” jest znakiem towarowym Spotify AB.

Rustify loguje się tym samym publicznym identyfikatorem klienta co inne otwarte klienty
Spotify i korzysta z **wewnętrznych, nieudokumentowanych API** Spotify. Spotify może je
w każdej chwili zmienić lub zablokować, a korzystanie z klientów firm trzecich może naruszać
Warunki korzystania ze Spotify. Używasz na własne ryzyko. Rustify nigdy nie obchodzi DRM:
dźwięk odtwarza wyłącznie oficjalny Soloist.

## Podziękowania

- [GPUI](https://github.com/zed-industries/zed) od Zed Industries: framework interfejsu (Apache-2.0)
- [librespot](https://github.com/librespot-org/librespot): rozpoznanie protokołu i schematy protobuf (MIT, zob. `proto/LICENSE-librespot`)
- [Spotify Soloist](https://developer.spotify.com/documentation/soloist): oficjalne odtwarzanie bez interfejsu
- Ikony oparte na [Material Design Icons](https://github.com/google/material-design-icons) (Apache-2.0)

## Współtworzenie

Zgłoszenia błędów i pull requesty są mile widziane. Nowy język łatwo dodać: wszystkie teksty
są w `src/i18n.rs` (jeden wiersz na tekst, a test sprawdza zgodność miejsc na wartości).

## Licencja

Rustify to wolne oprogramowanie: możesz je rozpowszechniać i modyfikować na warunkach
**GNU General Public License v3.0 lub nowszej**. Zob. [`LICENSE`](LICENSE).

Dołączone schematy protobuf w `proto/` pochodzą z librespot i pozostają na licencji MIT
(`proto/LICENSE-librespot`).
