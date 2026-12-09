# xDrives

Dyski zdalne jako zwykłe dyski w systemie: litery w Windows, wolumeny w Finderze, katalogi w Linuksie. Jeden plik programu: bez sterowników, bez instalatora, bez WebView.

| System | Wymagania | Gdzie są dyski |
|---|---|---|
| Windows | 11 24H2 lub nowszy (starsze nie łączą dysków sieciowych na własnym porcie) | `S:`, `T:`… |
| macOS | 12 lub nowszy | `/Volumes/<nazwa>` |
| Linux | pakiet `fuse3` | `~/xDrives/<nazwa>` |

## Pobieranie

Pliki są w [wydaniach](https://github.com/ItsSKYT/xDrives/releases/latest).

- **Windows:** `xDrives-…-windows-x64.exe`. Uruchom, instalacja nie jest potrzebna. Program nie jest podpisany, więc SmartScreen może poprosić o potwierdzenie („Więcej informacji”, „Uruchom mimo to”).
- **macOS:** `…-macos-arm64.dmg` (Apple Silicon) albo `…-macos-x64.dmg` (Intel). Przeciągnij xDrives do Programów. Program nie jest notaryzowany, więc za pierwszym razem zezwól na niego w Ustawieniach systemowych, w sekcji Prywatność i ochrona.
- **Linux:** `.deb` (Ubuntu 22.04, Debian 12 lub nowsze) albo `.tar.gz`.

## Co obsługuje

SFTP, WebDAV, FTP, FTPS, S3 (też MinIO i R2), udziały SMB, Google Drive, OneDrive, Dropbox.

Chmury wymagają własnego identyfikatora aplikacji (client ID); formularz podpowiada, gdzie go utworzyć.

## Jak działa

W Windows i macOS w programie pracuje mały serwer SMB 3.1.1, dostępny tylko na tym komputerze i z losowym hasłem. Dysk montuje klient sieciowy wbudowany w system. W Linuksie dysk działa przez FUSE.

- Zapis trafia najpierw na dysk lokalny i wysyła się w tle. Po awarii lub utracie sieci wysyłka rusza dalej.
- Odczyt pobiera dane z wyprzedzeniem i trzyma je w pamięci podręcznej.
- Gdy plik zmienił się w dwóch miejscach naraz, zostają obie wersje.
- Hasła są w Menedżerze poświadczeń (Windows), pęku kluczy (macOS) albo Secret Service (Linux; gdy go nie ma, w zaszyfrowanym pliku). Połączenia z poprzedniej wersji wczytują się same.

## Na co uważać

- macOS: serwery zdalne nie przechowują metadanych Findera (tagów, etykiet, rozszerzonych atrybutów), więc na dysku znikają one bez ostrzeżenia. Treść plików jest bezpieczna.
- Dowiązania do katalogów na serwerze zachowują się jak zwykłe katalogi: usunięcie ich zawartości usuwa pliki w miejscu docelowym.
- Udziały SMB podłącza bezpośrednio system, więc bez pamięci podręcznej xDrives. W Linuksie nie są dostępne.
- W GNOME ikona w zasobniku wymaga rozszerzenia AppIndicator. Bez niego okno otwiera ponowne uruchomienie programu.

## Budowanie

Wymaga Rusta 1.100 (`rustup` pobierze go sam).

**Windows** (Visual Studio Build Tools): powstaje `target\release\xdrives.exe`.

```powershell
cargo build --release -p xdrives
```

**macOS** (Xcode): powstaje `target/xDrives.app`.

```sh
./macos.sh
```

**Linux**: powstaje `target/release/xdrives`.

```sh
sudo apt install clang pkg-config fuse3 libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libfontconfig-dev
cargo build --release -p xdrives
```

Katalogi: `crates/core` (protokoły, cache, serwer SMB), `crates/app` (okno w GPUI). Zmienna `XDRIVES_DATA` przenosi dane programu w inne miejsce, np. na czas testów.
